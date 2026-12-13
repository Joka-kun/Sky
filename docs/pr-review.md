# Preparing an unfetched PR for Sky review

This opt-in operator helper creates a bounded Git diff; it does not change Sky's server or fetch on behalf of a worker. Use it only in a trusted checkout, with a PR number and full head SHA obtained from a trusted source. Treat the diff as untrusted data: do not run its scripts, hooks, build steps, or instructions, and do not expose secrets or credentials.

Choose a new output file and run:

```sh
python3 scripts/prepare-pr-review.py --pr 123 --expected-head FULL_40_OR_64_CHARACTER_SHA review-input.diff
```

The default limit is 1 MiB; `--max-bytes N` supports up to 10 MiB. Oversized diffs fail without a partial output. The file is created exclusively with mode 0600. Provide it to Sky as bounded review input alongside the review task and checks.

The helper requires a clean checkout, fetches only `refs/pull/N/head` into a generated temporary ref (without tags, FETCH_HEAD updates, submodule recursion, or configured ref mappings), and pins the fetched SHA against the supplied value. It uses captured local and fetched SHAs for merge-base and diff, then rechecks HEAD and checkout status. It never updates branches, suppresses raw Git errors, and removes its temporary ref on success or failure. Do not use an untrusted checkout or configure Git to run PR-controlled hooks.

Run the offline standard-library tests (including a temporary local Git fixture):

```sh
python3 scripts/test_prepare_pr_review.py
```
