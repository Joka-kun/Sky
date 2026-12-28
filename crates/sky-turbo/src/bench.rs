use crate::provider::{MeteredGateway, ModelTurnResponse, ToolCall};
use crate::types::{Contract, ProviderConfig, SkyError, SkyResult, UsageSummary};
use crate::worker::execute_delegation;
use std::fs;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct BenchRow {
    pub name: String,
    pub base_turns: u64,
    pub turbo_turns: u64,
    pub base_tokens: u64,
    pub turbo_tokens: u64,
    pub base_cost_micros: u64,
    pub turbo_cost_micros: u64,
    pub base_local_ms: u64,
    pub turbo_local_ms: u64,
    pub base_e2e_ms: u64,
    pub turbo_e2e_ms: u64,
}

fn project_e2e_ms(local_ms: u64, u: &UsageSummary) -> u64 {
    if u.cache_hit {
        return local_ms;
    }
    local_ms + u.turns * 600 + (u.output_tokens * 1000) / 80
}

fn pct_saved(base: u64, turbo: u64) -> String {
    if base == 0 {
        return "n/a".into();
    }
    format!("{:+.1}%", (turbo as f64 / base as f64 - 1.0) * 100.0)
}

fn run_pair(
    name: &str,
    base_c: &Contract,
    turbo_c: &Contract,
    base_turns: Vec<ModelTurnResponse>,
    turbo_turns: Vec<ModelTurnResponse>,
    runs: &Path,
    db: &Path,
) -> SkyResult<BenchRow> {
    let provider = ProviderConfig {
        model: "bench-metered".into(),
        ..ProviderConfig::default()
    };
    let gw_base = MeteredGateway::new(base_turns, false);
    let t0 = Instant::now();
    let base_rec = execute_delegation(base_c, &provider, runs, db, &gw_base)?;
    let base_local_ms = t0.elapsed().as_millis() as u64;

    let gw_turbo = MeteredGateway::new(turbo_turns, true);
    let t1 = Instant::now();
    let turbo_rec = execute_delegation(turbo_c, &provider, runs, db, &gw_turbo)?;
    let turbo_local_ms = t1.elapsed().as_millis() as u64;

    if base_rec.state != "SUCCEEDED" {
        return Err(SkyError::Provider(format!("baseline '{name}' failed")));
    }
    if turbo_rec.state != "SUCCEEDED" {
        return Err(SkyError::Provider(format!("turbo '{name}' failed")));
    }

    Ok(BenchRow {
        name: name.into(),
        base_turns: base_rec.usage.turns,
        turbo_turns: turbo_rec.usage.turns,
        base_tokens: base_rec.usage.input_tokens + base_rec.usage.output_tokens,
        turbo_tokens: turbo_rec.usage.input_tokens + turbo_rec.usage.output_tokens,
        base_cost_micros: base_rec.usage.estimated_cost_micros,
        turbo_cost_micros: turbo_rec.usage.estimated_cost_micros,
        base_local_ms,
        turbo_local_ms,
        base_e2e_ms: project_e2e_ms(base_local_ms, &base_rec.usage),
        turbo_e2e_ms: project_e2e_ms(turbo_local_ms, &turbo_rec.usage),
    })
}

fn tc(id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments_json: args.into(),
    }
}

fn turn(content: &str, calls: Vec<ToolCall>) -> ModelTurnResponse {
    ModelTurnResponse {
        content: content.into(),
        tool_calls: calls,
        finish_reason: "tool_calls".into(),
        ..ModelTurnResponse::default()
    }
}

pub fn run_ab_benchmark() -> SkyResult<Vec<BenchRow>> {
    let base = std::env::temp_dir().join(format!(
        "sky-turbo-bench-{}-{}",
        std::process::id(),
        crate::worker::now_ns()
    ));
    fs::create_dir(&base).map_err(|e| SkyError::Io(e.to_string()))?;
    let result = run_in(&base);
    crate::store::close_store(&base.join("sky.db"));
    fs::remove_dir_all(&base).map_err(|e| SkyError::Io(format!("clean up benchmark: {e}")))?;
    result
}

fn run_in(base: &Path) -> SkyResult<Vec<BenchRow>> {
    let proj = base.join("project");
    let runs = base.join("runs");
    let db = base.join("sky.db");
    fs::create_dir_all(&proj).map_err(|e| SkyError::Io(e.to_string()))?;

    fs::write(
        proj.join("calc.sh"),
        "#!/bin/sh\nRATE=10\nQTY=4\necho $((RATE * QTY + 1))\n",
    )
    .map_err(|e| SkyError::Io(e.to_string()))?;

    let mut big_api = String::from("import json\nimport math\n\n");
    for i in 0..35 {
        big_api.push_str(&format!(
            "def compute_metric_{i}(value: int, weight: float) -> float:\n"
        ));
        for j in 0..7 {
            big_api.push_str(&format!(
                "    step_{j} = (value + {j}) * weight + 0.00125\n"
            ));
        }
        big_api.push_str("    return step_6\n\n");
    }
    fs::write(proj.join("metrics_api.py"), &big_api).map_err(|e| SkyError::Io(e.to_string()))?;

    let noisy = "#!/bin/sh\n\
        i=1; while [ $i -le 120 ]; do printf '\\033[32mPASS\\033[0m case_%d ok\\n' $i; i=$((i+1)); done\n\
        out=$(sh calc.sh)\n\
        if [ \"$out\" != \"40\" ]; then printf '\\033[31mFAIL\\033[0m AssertionError: expected 40 got %s\\n' \"$out\"; exit 1; fi\n";
    fs::write(proj.join("noisy_test.sh"), noisy).map_err(|e| SkyError::Io(e.to_string()))?;

    let proj_s = proj.display().to_string();
    let mut rows = Vec::new();

    // 1. Bugfix (4-turn vs fused 1-turn)
    rows.push(run_pair(
        "1. Bugfix (4-turn vs 1-turn)",
        &Contract {
            project: proj_s.clone(),
            request_id: "s1-base".into(),
            task: "Fix calc.sh to output 40.".into(),
            write_paths: vec!["calc.sh".into()],
            checks: vec!["[ \"$(sh calc.sh)\" = \"40\" ]".into()],
            turbo_mode: false,
            enable_cache: false,
            ..Contract::default()
        },
        &Contract {
            project: proj_s.clone(),
            request_id: "s1-turbo".into(),
            task: "Fix calc.sh to output 40.".into(),
            write_paths: vec!["calc.sh".into()],
            checks: vec!["[ \"$(sh calc.sh)\" = \"40\" ]".into()],
            turbo_mode: true,
            enable_cache: true,
            ..Contract::default()
        },
        vec![
            turn("Read", vec![tc("1", "code_read", r#"{"path":"calc.sh"}"#)]),
            turn("Edit", vec![tc("2", "code_edit", r#"{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}"#)]),
            turn("Check", vec![tc("3", "run_checks", "{}")]),
            turn("Done", vec![tc("4", "finish", r#"{"summary":"fixed"}"#)]),
        ],
        vec![turn("Fused", vec![tc("1", "batch_edit_verify", r#"{"edits":[{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}],"summary":"fixed"}"#)])],
        &runs,
        &db,
    )?);

    // 2. Large context (raw vs skeleton)
    rows.push(run_pair(
        "2. Large context (raw vs skeleton)",
        &Contract {
            project: proj_s.clone(),
            request_id: "s2-base".into(),
            task: "Check metrics_api.py and fix calc.sh.".into(),
            read_paths: vec!["metrics_api.py".into()],
            write_paths: vec!["calc.sh".into()],
            checks: vec!["[ \"$(sh calc.sh)\" = \"40\" ]".into()],
            turbo_mode: false,
            enable_cache: false,
            ..Contract::default()
        },
        &Contract {
            project: proj_s.clone(),
            request_id: "s2-turbo".into(),
            task: "Check metrics_api.py and fix calc.sh.".into(),
            read_paths: vec!["metrics_api.py".into()],
            write_paths: vec!["calc.sh".into()],
            checks: vec!["[ \"$(sh calc.sh)\" = \"40\" ]".into()],
            turbo_mode: true,
            enable_cache: false,
            ..Contract::default()
        },
        vec![
            turn("Read", vec![tc("1", "code_read", r#"{"path":"metrics_api.py"}"#), tc("2", "code_read", r#"{"path":"calc.sh"}"#)]),
            turn("Edit", vec![tc("3", "code_edit", r#"{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}"#)]),
            turn("Check", vec![tc("4", "run_checks", "{}")]),
            turn("Done", vec![tc("5", "finish", r#"{"summary":"fixed"}"#)]),
        ],
        vec![turn("Fused", vec![tc("1", "batch_edit_verify", r#"{"edits":[{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}],"summary":"fixed"}"#)])],
        &runs,
        &db,
    )?);

    // 3. Noisy test retry (raw vs distilled)
    rows.push(run_pair(
        "3. Noisy test retry (distilled)",
        &Contract {
            project: proj_s.clone(),
            request_id: "s3-base".into(),
            task: "Fix calc.sh so noisy_test.sh passes.".into(),
            check_inputs: vec!["noisy_test.sh".into()],
            write_paths: vec!["calc.sh".into()],
            checks: vec!["sh noisy_test.sh".into()],
            turbo_mode: false,
            enable_cache: false,
            ..Contract::default()
        },
        &Contract {
            project: proj_s.clone(),
            request_id: "s3-turbo".into(),
            task: "Fix calc.sh so noisy_test.sh passes.".into(),
            check_inputs: vec!["noisy_test.sh".into()],
            write_paths: vec!["calc.sh".into()],
            checks: vec!["sh noisy_test.sh".into()],
            turbo_mode: true,
            enable_cache: false,
            ..Contract::default()
        },
        vec![
            turn("Read", vec![tc("1", "code_read", r#"{"path":"calc.sh"}"#)]),
            turn("Wrong", vec![tc("2", "code_edit", r#"{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY + 2"}"#)]),
            turn("Check", vec![tc("3", "run_checks", "{}")]),
            turn("Fix", vec![tc("4", "code_edit", r#"{"path":"calc.sh","target":"RATE * QTY + 2","replacement":"RATE * QTY"}"#)]),
            turn("Check", vec![tc("5", "run_checks", "{}")]),
            turn("Done", vec![tc("6", "finish", r#"{"summary":"fixed"}"#)]),
        ],
        vec![
            turn("Try1", vec![tc("1", "batch_edit_verify", r#"{"edits":[{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY + 2"}]}"#)]),
            turn("Try2", vec![tc("2", "batch_edit_verify", r#"{"edits":[{"path":"calc.sh","target":"RATE * QTY + 2","replacement":"RATE * QTY"}],"summary":"fixed"}"#)]),
        ],
        &runs,
        &db,
    )?);

    // 4. 3x parallel checks (seq vs std::thread::scope)
    let checks3 = vec![
        "sleep 0.12 && [ \"$(sh calc.sh)\" = \"40\" ]".into(),
        "sleep 0.12 && grep -q 'RATE=10' calc.sh".into(),
        "sleep 0.12 && grep -q 'QTY=4' calc.sh".into(),
    ];
    rows.push(run_pair(
        "4. 3x checks (seq vs parallel)",
        &Contract {
            project: proj_s.clone(),
            request_id: "s4-base".into(),
            task: "Fix calc.sh and pass 3 checks.".into(),
            write_paths: vec!["calc.sh".into()],
            checks: checks3.clone(),
            turbo_mode: false,
            enable_cache: false,
            ..Contract::default()
        },
        &Contract {
            project: proj_s.clone(),
            request_id: "s4-turbo".into(),
            task: "Fix calc.sh and pass 3 checks.".into(),
            write_paths: vec!["calc.sh".into()],
            checks: checks3,
            turbo_mode: true,
            enable_cache: false,
            ..Contract::default()
        },
        vec![
            turn("Read", vec![tc("1", "code_read", r#"{"path":"calc.sh"}"#)]),
            turn("Edit", vec![tc("2", "code_edit", r#"{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}"#)]),
            turn("Check", vec![tc("3", "run_checks", "{}")]),
            turn("Done", vec![tc("4", "finish", r#"{"summary":"fixed"}"#)]),
        ],
        vec![turn("Fused", vec![tc("1", "batch_edit_verify", r#"{"edits":[{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}],"summary":"fixed"}"#)])],
        &runs,
        &db,
    )?);

    // 5. Repeat task (BLAKE3 SQLite task cache hit -> 0 tokens!)
    rows.push(run_pair(
        "5. Repeat task (BLAKE3 cache)",
        &Contract {
            project: proj_s.clone(),
            request_id: "s5-base".into(),
            task: "Fix calc.sh to output 40.".into(),
            write_paths: vec!["calc.sh".into()],
            checks: vec!["[ \"$(sh calc.sh)\" = \"40\" ]".into()],
            turbo_mode: false,
            enable_cache: false,
            ..Contract::default()
        },
        &Contract {
            project: proj_s,
            request_id: "s5-turbo-repeat".into(),
            task: "Fix calc.sh to output 40.".into(),
            write_paths: vec!["calc.sh".into()],
            checks: vec!["[ \"$(sh calc.sh)\" = \"40\" ]".into()],
            turbo_mode: true,
            enable_cache: true,
            ..Contract::default()
        },
        vec![
            turn("Read", vec![tc("1", "code_read", r#"{"path":"calc.sh"}"#)]),
            turn(
                "Edit",
                vec![tc(
                    "2",
                    "code_edit",
                    r#"{"path":"calc.sh","target":"RATE * QTY + 1","replacement":"RATE * QTY"}"#,
                )],
            ),
            turn("Check", vec![tc("3", "run_checks", "{}")]),
            turn("Done", vec![tc("4", "finish", r#"{"summary":"fixed"}"#)]),
        ],
        vec![],
        &runs,
        &db,
    )?);

    Ok(rows)
}

pub fn format_bench_summary(rows: &[BenchRow]) -> String {
    let mut out = String::from(
        "Offline scripted fixtures. Token counts, API cost and end-to-end time are estimates. Only local time is measured.\n",
    );
    let (mut bt, mut tt, mut bk, mut tk, mut bc, mut tc_, mut bl, mut tl, mut be, mut te) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    for r in rows {
        bt += r.base_turns;
        tt += r.turbo_turns;
        bk += r.base_tokens;
        tk += r.turbo_tokens;
        bc += r.base_cost_micros;
        tc_ += r.turbo_cost_micros;
        bl += r.base_local_ms;
        tl += r.turbo_local_ms;
        be += r.base_e2e_ms;
        te += r.turbo_e2e_ms;
        out.push_str(&format!(
            "{}: turns {}->{} ({}), toks {}->{} ({}), cost {}->{}u$ ({}), local {}->{}ms ({}), e2e {}->{}ms ({})\n",
            r.name,
            r.base_turns, r.turbo_turns, pct_saved(r.base_turns, r.turbo_turns),
            r.base_tokens, r.turbo_tokens, pct_saved(r.base_tokens, r.turbo_tokens),
            r.base_cost_micros, r.turbo_cost_micros, pct_saved(r.base_cost_micros, r.turbo_cost_micros),
            r.base_local_ms, r.turbo_local_ms, pct_saved(r.base_local_ms, r.turbo_local_ms),
            r.base_e2e_ms, r.turbo_e2e_ms, pct_saved(r.base_e2e_ms, r.turbo_e2e_ms),
        ));
    }
    out.push_str(&format!(
        "TOTAL: turns {bt}->{tt} ({}), toks {bk}->{tk} ({}), cost {bc}->{tc_}u$ ({}), local {bl}->{tl}ms ({}), e2e {be}->{te}ms ({})\n",
        pct_saved(bt, tt),
        pct_saved(bk, tk),
        pct_saved(bc, tc_),
        pct_saved(bl, tl),
        pct_saved(be, te),
    ));
    out
}
