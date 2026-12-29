"""Build an independent proposal and public fixture bank; never start a model."""
from __future__ import annotations

import hashlib
import itertools
import json
from pathlib import Path
import shutil
import subprocess
import sys

W = Path(__file__).resolve().parent
D = W.parents[1]
E = D / 'provenance/sky-mini-swe-v348'
R = D / 'workspace/fixtures'
Q = D / 'provenance/large-study-v332'
UP = W / 'vendor/mini-swe-agent'
COMMIT = '04d809ceab9df28f9adaed044884180159172930'
ARMS = ('sky', 'mini')
TASK_INSTRUCTION = ('Implement every requirement in TASK.md. Read the supplied files yourself. '
                    'Only solution.py may change. Preserve TASK.md, acceptance.py, all file modes '
                    'and the project file set. Run the public check: python3 -B acceptance.py .')
SKY_ECONOMY = {'selective_inputs': True, 'prefill_sources': False, 'prefill_references': False}


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')


def inventory(root: Path) -> dict:
    result = {}
    for path in sorted(root.rglob('*')):
        if path.is_symlink():
            raise ValueError('Symlink in public fixture: ' + str(path))
        if path.is_file():
            result[str(path.relative_to(root))] = {'sha256': sha(path), 'mode': path.stat().st_mode & 0o777}
    return result


def prepare() -> None:
    assert subprocess.check_output(['git', '-C', str(UP), 'rev-parse', 'HEAD'], text=True).strip() == COMMIT
    assert not subprocess.check_output(['git', '-C', str(UP), 'status', '--porcelain'], text=True).strip()
    bank = json.loads((R / 'BANK.json').read_text())
    rows = bank['rows']
    main = sorted(r['label'] for r in rows if r['split'] == 'main')
    dev = sorted(r['label'] for r in rows if r['split'] == 'dev')
    assert len(main) == 200 and len(dev) == 50 and not set(main) & set(dev)
    manifests = {}
    for row in rows:
        label = row['label']
        source, target = R / 'bank' / label / 'public', W / 'bank' / label / 'public'
        original = inventory(source)
        assert set(original) == {'TASK.md', 'solution.py', 'acceptance.py'}
        if not target.exists():
            shutil.copytree(source, target)
        assert inventory(target) == original
        manifests[label] = {'split': row['split'], 'entry_point': row['entry_point'], 'files': original,
                            'source_task_id': row['source_task_id']}
    orders = list(itertools.permutations(ARMS))
    schedule = []
    for i, task in enumerate(main):
        for repeat in range(1, 5):
            schedule.append({'block_id': f'{task}-r{repeat}', 'task': task, 'repeat': repeat,
                             'order': orders[(i * 4 + repeat - 1) % len(orders)], 'split': 'main'})
    binary = W / 'bin/sky-v177'
    binary.parent.mkdir(exist_ok=True)
    if not binary.exists():
        shutil.copy2(R / 'bin/sky-v177', binary)
    assert sha(binary) == sha(R / 'bin/sky-v177') == '456b52fdf14360ef6cfd43908eb7d3b65fbe9d0cd903900e08d735f808fe9f76'
    upstream_files = {p: sha(UP / p) for p in subprocess.check_output(
        ['git', '-C', str(UP), 'ls-files'], text=True).splitlines() if (UP / p).is_file()}
    # Hash private graders, never copy their contents into a worker fixture.
    private_pins = {str(p): sha(p) for p in sorted((Q / 'private').rglob('oracle.pkl'))}
    private_pins.update({str(p): sha(p) for p in [Q / 'judge.py', R / 'grade.py', R / 'fixture.py']})
    save(E / 'UPSTREAM.json', {'repository': 'https://github.com/SWE-agent/mini-swe-agent',
                              'commit': COMMIT, 'version': '2.4.6', 'license': 'MIT',
                              'source_unmodified': True, 'tracked_file_sha256': upstream_files,
                              'execution': 'pinned source via PYTHONPATH; minimal imported dependencies only; no global installation'})
    save(E / 'TASKS.json', {'dataset': bank['dataset'], 'main': main, 'dev': dev, 'tasks': manifests,
                           'source_bank_sha256': sha(R / 'BANK.json'), 'new_tasks': False})
    save(E / 'SCHEDULE-PROPOSED.json', schedule)
    save(E / 'PRIVATE-GRADER-PINS.json', private_pins)
    save(E / 'DESIGN-PROPOSED.json', {
        'version': 'v348', 'status': 'PROPOSED_NO_MODEL_CALLS', 'current_study_is_separate': True,
        'route': 'codex/gpt-6-luna', 'reasoning_effort': 'high', 'endpoint': 'chat/completions',
        'service_tier': 'default', 'stream': True, 'max_output_tokens': 12000,
        'revision': 'two-arms-no-preload-r1',
        'arms': list(ARMS), 'primary_contrast': ['sky', 'mini'],
        'initial_information': {'shared_task_instruction': TASK_INSTRUCTION,
                                'shared_task_instruction_sha256': hashlib.sha256(TASK_INSTRUCTION.encode()).hexdigest(),
                                'task_delivery': 'identical instruction points to TASK.md in the workspace; neither TASK.md nor other file contents are inlined',
                                'files': ['TASK.md', 'solution.py', 'acceptance.py'],
                                'automatic_source_reads': False, 'source_preloading': False,
                                'agents_choose_their_own_file_reads': True,
                                'sky_legacy_prefill_environment': 'excluded from isolated child environment'},
        'main_tasks': 200, 'development_tasks': 50, 'repeats': 4, 'matched_blocks': 800,
        'planned_main_worker_roots': 1600, 'model_parents': 0, 'controller': 'deterministic, no LLM',
        'historical_main_results_reused': False, 'simultaneous_blocks': 1,
        'order': 'two orders balanced overall (400 each) and within each task (two each)',
        'budgets': {'model_requests': 32, 'seconds': 600, 'tool_calls': 96, 'context_utf8_bytes': 192000},
        'sky': {'binary_sha256': sha(binary), 'economy': SKY_ECONOMY,
                'same_v177_as_historical_study': True,
                'new_comparison_policy_only': 'source/reference prefill disabled; historical study config unchanged'},
        'mini': {'commit': COMMIT, 'version': '2.4.6', 'agent': 'DefaultAgent',
                 'template': 'config/mini.yaml, unchanged system/instance/observation/format-error',
                 'model_adapter': 'OpenRouterModel subclass; local OmniRoute HTTP/SSE only',
                 'overrides': {'step_limit': 32, 'cost_limit': 0, 'wall_time_limit_seconds': 600,
                               'retry_attempts': 1, 'cost_tracking': 'ignore_errors'},
                 'mini_task_payload': 'exact shared task instruction; no file contents in prompt'},
        'shared_environment_required': 'same existing rootless OCI Python image, UID, working files, file modes, CPU/memory/time/network limits; no VM or mount changes',
        'image': 'docker.io/library/python@sha256:26730869004e2b9c4b9ad09cab8625e81d256d1ce97e72df5520e806b1709f92',
        'scope': {'read': ['TASK.md', 'solution.py', 'acceptance.py'], 'write': ['solution.py'],
                  'public_check': ['python3', '-B', 'acceptance.py', '.'], 'private_oracle_visible': False},
        'strict_quality': 'declared submission, valid unchanged scope/modes, delivered solution, independent public check, official full EvalPlus base+plus pass; no budget/transport failure',
        'usage_acceptance_is_separate': True,
        'metrics': ['strict_quality', 'functional_private_pass', 'public_pass', 'delivery', 'scope',
                    'logical_input_plus_output', 'cached_input', 'uncached_input', 'output_including_reasoning',
                    'requests', 'tool_calls', 'controller_prereads', 'worker_seconds', 'wall_seconds_with_grading',
                    'operational_attrition', 'known_usage', 'unknown_usage_attempts'],
        'inference': {'unit': 'task, 200 clusters; four repetitions per task are not four independent tasks',
                      'bootstrap_samples': 20000, 'bootstrap_seed': 348332,
                      'cost_estimand': 'ratio of summed tokens, all assigned outcomes, not only successful survivors',
                      'success_normalized_diagnostic': 'all known tokens / strict accepted count; unknown disclosed, not zero',
                      'primary_claim_gate': 'quality delta lower 95% >=0 AND logical cost ratio upper 95% <1 AND complete usage; no generic quality claim with degenerate interval',
                      'secondary': 'component metrics are descriptive; no multiple uncorrected confirmatory claims'},
        'failure_policy': 'No hidden transport/admission retries. Preserve raw intents/receipts/results, drain then stop on infra/unknown; separate preregistration required for replacement. Quality and budget failures remain outcomes.',
        'cache_policy': 'no cache warming/flush/salt; balanced order; report cached and uncached separately; cache miss rate not causally assigned',
        'mac_free_gib_min': 5, 'ssd_free_gib_min': 20,
        'live_launch_authorized_by_this_proposal': False, 'live_qualification': 'NOT_RUN',
        'publication_authorized': False, 'billing_claim': False, 'repository_generalization_claim': False,
        'contamination_possible_public_MBPP': True,
        'mechanism_causality': 'Sky versus minimal mini with equal task/files and self-directed reads, no preload on either arm; whole harness package, not individual mechanisms',
    })
    (E / 'DEPENDENCIES-LOCK.txt').write_text(subprocess.check_output([sys.executable, '-m', 'pip', 'freeze'], text=True))
    # Supplement is read-only evidence, not a replacement of the preservation baseline.
    save(E / 'INPUT-PINS.json', {'private_graders': private_pins, 'public_fixture_files': manifests,
                               'sky_binary': {'path': str(binary), 'sha256': sha(binary)}})
    print(json.dumps({'prepared': True, 'main_tasks': len(main), 'dev_tasks': len(dev),
                      'blocks': len(schedule), 'planned_roots': len(schedule) * len(ARMS), 'model_calls': 0}))


if __name__ == '__main__':
    prepare()
