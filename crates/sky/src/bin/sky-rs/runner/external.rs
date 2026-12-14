// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Run the external agent once, then import only the reviewed scope into a
//! separate Sky worker. No command, test result or receipt comes from the CLI.
use super::*;
use crate::antigravity::{self, Report};
use sky::{native_fs::Root, sha256};

const BRIEF: &str = "SKY-BRIEF.md";
const SCOPE: &str = "AGY_SCOPE_VIOLATION";
struct Stage {
    work: util::TempDir,
    files: BTreeMap<String, String>,
    directories: BTreeSet<PathBuf>,
}

impl Stage {
    fn prepare(plan: &Plan) -> Result<Self, String> {
        let work = util::TempDir::new()?;
        if work.path().starts_with(&plan.project) || work.path().starts_with(&plan.base) {
            return Err("AGY_UNSAFE_TMPDIR".into());
        }
        let visible: Vec<_> = plan
            .selection
            .files
            .keys()
            .filter(|p| !plan.check_only.contains(*p))
            .cloned()
            .collect();
        let mut directories = BTreeSet::new();
        for name in visible.iter().chain(&plan.scope.creates) {
            if name
                .split('/')
                .next()
                .is_some_and(|part| part.eq_ignore_ascii_case(BRIEF))
            {
                return Err("AGY_RESERVED_PATH".into());
            }
            for parent in Path::new(name)
                .ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
            {
                directories.insert(parent.to_owned());
            }
        }
        for directory in &directories {
            util::ensure_dir(&work.path().join(directory), 0o700)?;
        }
        let mut files = BTreeMap::new();
        for name in &visible {
            let original = &plan.selection.files[name];
            util::write_new(
                &work.path().join(name),
                &original.bytes,
                0o600 | (original.mode & 0o111),
            )?;
            files.insert(name.clone(), original.sha256.clone());
        }
        let brief = sky::json::stringify(&obj(vec![
            ("task", s(&plan.task_text)),
            ("inputs", util::strings(&visible)),
            ("writable", util::strings(&plan.scope.writable)),
            ("create", util::strings(&plan.scope.creates)),
        ]));
        util::write_new(&work.path().join(BRIEF), brief.as_bytes(), 0o600)?;
        files.insert(BRIEF.into(), sha256::hex(brief.as_bytes()));
        Ok(Self {
            work,
            files,
            directories,
        })
    }

    fn collect(&self, plan: &Plan, contract: &str) -> Result<String, String> {
        let root = Root::open(self.work.path()).map_err(|_| SCOPE)?;
        let mut pending = vec![PathBuf::new()];
        let mut found = BTreeSet::new();
        let mut changes = Vec::new();
        let mut bytes = 0usize;
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(self.work.path().join(&dir)).map_err(|_| SCOPE)? {
                let entry = entry.map_err(|_| SCOPE)?;
                let kind = entry.file_type().map_err(|_| SCOPE)?;
                let relative = dir.join(entry.file_name());
                if kind.is_dir() && self.directories.contains(&relative) {
                    pending.push(relative);
                    continue;
                }
                let name = relative.to_str().ok_or(SCOPE)?.to_owned();
                let before = self.files.get(&name);
                if !kind.is_file()
                    || before.is_none() && !plan.scope.creates.contains(&name)
                    || !found.insert(name.clone())
                {
                    return Err(SCOPE.into());
                }
                let after = root
                    .read(&name, selection::MAX_FILE as usize)
                    .map_err(|_| SCOPE)?
                    .ok_or(SCOPE)?;
                let executable = plan
                    .selection
                    .files
                    .get(&name)
                    .map_or(0, |f| f.mode & 0o111);
                if after.mode & 0o111 != executable {
                    return Err(SCOPE.into());
                }
                if Some(&after.sha256) == before {
                    continue;
                }
                if !plan.scope.writable.contains(&name) {
                    return Err(SCOPE.into());
                }
                bytes += after.bytes.len();
                if bytes > 1 << 20 {
                    return Err("AGY_PATCH_TOO_LARGE".into());
                }
                let content = String::from_utf8(after.bytes).map_err(|_| "AGY_TEXT_ONLY")?;
                if content.contains('\0') {
                    return Err("AGY_TEXT_ONLY".into());
                }
                changes.push(obj(vec![
                    ("path", s(name)),
                    ("before_sha256", opt_s(before.map(String::as_str))),
                    ("after_sha256", s(after.sha256)),
                    ("content", s(content)),
                ]));
            }
        }
        if self.files.keys().any(|name| !found.contains(name)) {
            return Err(SCOPE.into());
        }
        if changes.is_empty() {
            return Err("AGY_NO_CHANGES".into());
        }
        let encoded = sky::json::stringify(&obj(vec![
            ("contract_sha256", s(contract)),
            ("changes", JsonValue::Array(changes)),
        ]));
        if encoded.len() > 4 << 20 {
            return Err("AGY_PATCH_TOO_LARGE".into());
        }
        Ok(encoded)
    }
}

impl Run<'_> {
    fn agent_patch(&self, report: &mut Report) -> Result<(), String> {
        let plan = &self.plan;
        let stage = Stage::prepare(plan)?;
        let run = Root::open(&self.run)?;
        let digest = |file: &str| {
            run.read(file, 4 << 20)?
                .map(|f| f.sha256)
                .ok_or_else(|| "AGY_CONTRACT_CHANGED".to_owned())
        };
        let sealed = digest("task.contract")?;
        let policy = digest("operator.json")?;
        let exe = antigravity::executable(&plan.base)?;
        if exe.starts_with(&plan.project) {
            return Err("AGY_BINARY_IN_PROJECT".into());
        }
        antigravity::invoke(
            &exe,
            stage.work.path(),
            &plan.config.model,
            report,
            self.deadline(),
            || {
                self.run.join("cancel").exists()
                    || self.cancel_path.as_deref().is_some_and(Path::exists)
            },
        )?;
        if sealed != digest("task.contract")? || policy != digest("operator.json")? {
            return Err("AGY_CONTRACT_CHANGED".into());
        }
        if plan
            .selection
            .source_change(
                &plan.project,
                &Root::open(&plan.project)?,
                &plan.scope.creates,
            )?
            .is_some()
        {
            return Err("AGY_SOURCE_CHANGED".into());
        }
        let patch = stage.collect(plan, &sealed)?;
        run.create("AGENT-PATCH.json", patch.as_bytes(), 0o600)?;
        report.patch = Some(sha256::hex(patch.as_bytes()));
        Ok(())
    }

    pub(super) fn execute_antigravity(
        &self,
        docs: &contract::Documents,
    ) -> Result<Outcome, String> {
        let mut report = Report::default();
        let outcome = self
            .agent_patch(&mut report)
            .and_then(|_| self.launch(Route::Antigravity, report.patch.as_deref()));
        match outcome {
            Ok(exit) => self.finish(docs, &self.response(), exit, Some(&report)),
            Err(error) => {
                let usage = if report.started {
                    report.tokens()
                } else {
                    before_worker_usage()
                };
                let mut result = terminal_failure_result(
                    &self.run,
                    &self.plan.config,
                    self.check_backend,
                    self.started,
                    &error,
                );
                util::set_field(&mut result, "usage", usage);
                util::set_field(&mut result, "external_agent", report.json());
                if error == "CANCELLED" {
                    util::set_field(&mut result, "status", s("CANCELLED"));
                    record_cancel_source(&mut result, self.cancel_path.as_deref());
                }
                persist_terminal_failure(&self.run, &self.trace, &result)?;
                Ok((result, 1))
            }
        }
    }
}
