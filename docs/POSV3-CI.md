# POS v3 CI and release build on Flow (radiance-flow#26)

GitHub Actions is stopped for the org (billing), so radiance-pos's two workflows move to Flow, run on ribs02 as
`ghrunner`. Only features that were in the deployed Flow (server 3b372d9, ribs02 worker 20249b0) are used.

| GitHub Actions | Flow pipeline (in radiance-pos `.flow/`) | ribs02 job | What it does |
|---|---|---|---|
| `ci.yml` (every push and PR) | `ci.yml` = `posv3-ci`, push to any branch | `posv3.ci` (1200 s) | fetch the sha, `php -l`, `npm ci`, `tools/build-js.sh --check`, PHPUnit 11 |
| `deploy.yml` (push to main) | `release.yml` = `posv3-release`, push to main | `posv3.release` (2700 s) | static musl `rpos-report`, the same checks, the release tree, one `Release <sha7>: <subject>` commit on `deploy` |

Files in this repo: `deploy/ribs02/flow-posv3-build` (the wrapper), `deploy/ribs02/worker.posv3-build.toml` (the two
jobs), `deploy/ribs02/install-posv3-build-deps.sh` (root), `deploy/posv3-pipelines/.flow/{ci,release}.yml` (copied into
radiance-pos), and the tests `the_ribs02_posv3_build_jobs_parse` (worker) and `crates/pipelines/tests/posv3_pipelines.rs`.

## What runs where
- Both jobs run `/opt/radiance-flow/flow-posv3-build ci|release` as `ghrunner` at `nice -n 19`, in a fresh
  `/srv/build/flow-posv3/<sha7>-<mode>` (TMPDIR inside it, removed at the end, success or failure). The only parameter is
  `sha` (`^[0-9a-f]{40}$`, from `source.sha`: the commit the `.flow` file was loaded from; a webhook body never reaches ribs02).
- The org token is `ghrunner`'s `~/.config/radiance-flow/github-token`. git gets it only through `GIT_ASKPASS` reading that
  file (never an argument, URL or environment value); user and system git config are ignored.
- Caches shared by every run: npm `~/.cache/flow-posv3-npm`, Cargo's registry in `~/.cargo`. Each run has its own
  `CARGO_TARGET_DIR`, so the Rust build is from scratch every time (nothing stale can reach a release).
- PHPUnit is the pinned `phpunit-11.phar` in `/opt/flow-tools/phpunit/` (path in the job's `env`).
  PHPUnit runs with its `TMPDIR` in `/var/tmp` (removed after), not in the work folder: `tools/seed-demo.php` treats anything
  under `/srv/build` as a copy and `SeedDemoTest` expects a shop file to be refused (GitHub's temp is `/tmp`).
- Timing (ribs02, nice 19, shared disk): PHPUnit alone is 8 to 9.5 minutes (2480 tests), a release about 25 minutes. The 1200 s CI timeout is
  tight if ribs02 is busy: raise `posv3.ci` to 1800 if it times out.
- Same environment as GitHub's runner: `TZ=UTC`, `LANG=C.UTF-8`, PHP 8.5 and Node 24 from the ribs02 packages.
- **ci** fetches exactly the sha (shallow). Outputs: `ok`, `tests`, `failures`.
- **release** fetches the full history of main, refuses a sha that is not an ancestor of origin/main, and then does what
  `deploy.yml` did: report tests and the musl build (`file` must say static), the checks, the `cp -a` release tree, minified
  JS and CSS, `public/build.txt`, `vat-exempt-index.php`, `asset-hashes.php`, the required-files test, then a worktree on
  `origin/deploy` (orphan if none) with the contents replaced, `git add -A -f`, the commit `Release <sha7>: <subject>` by
  `Radiance Flow <flow@radianceph.com>`, and a fast-forward push. It pushes only if the sha is still an ancestor of
  origin/main. Nothing changed: exit 0 with a note. Outputs: `release_commit`, `rel_sha7`, `changed`.
- One release at a time: `flock /srv/build/flow-posv3/.release.lock`. A second push waits (the Flow `unique` key is per sha,
  so only a re-delivery of the same commit is dropped). A release for a commit older than the one already on `deploy` is
  skipped (the deploy branch never goes back). The staging pipeline, which waits for "Release <sha7>:" on `deploy`, is unchanged.
- The commit message and tree are the same as GitHub's. Differences: the author is Flow's (not `github-actions[bot]`), and
  `public/build.txt` and the content-hashed asset names change per build as before.

## Switch on (the orchestrator)
1. On ribs02 as root: `sudo bash deploy/ribs02/install-posv3-build-deps.sh`; append `deploy/ribs02/worker.posv3-build.toml`
   to `/etc/radiance-flow/worker.toml`; install `deploy/ribs02/flow-posv3-build` to `/opt/radiance-flow/` (root, 755) and
   restart the worker (it must be the build with these jobs, 20249b0 or later is fine; the jobs are plain config).
2. Copy `deploy/posv3-pipelines/.flow/ci.yml` and `release.yml` into radiance-pos `.flow/` (PR to main).
3. Webhook on radiance-pos (Flow, **Webhooks**, a repo hook targeting `Radiance-Philippines/radiance-pos`, **Pushes**). Do not
   put the `ref equals refs/heads/main` filter on it: `ci.yml` needs pushes of every branch. (If the GitHub App covers the repo,
   nothing to add.) Pull requests are not needed (see below).
4. Push a branch: `posv3-ci` must pass. Merge to main: `posv3-release` must leave `Release <sha7>: …` on `deploy`
   (compare with the last GitHub one, as radianceph did).
5. Then switch GitHub off: in radiance-pos delete (or `git mv` to `.github/disabled/`) `.github/workflows/ci.yml` and `deploy.yml`
   in one PR, or run `gh workflow disable CI -R Radiance-Philippines/radiance-pos` and
   `gh workflow disable "Build the release into the deploy branch" -R Radiance-Philippines/radiance-pos`.
   Never leave both on: two builders push to `deploy`.

## Pull requests
Flow refuses `job:` steps on pull requests (docs/STEPS.md section 5: the PR's code never runs an allow-listed machine job
that holds a token), so `ci.yml` has no `pull_request` trigger. A PR branch is tested when it is pushed, and Flow posts a commit
status only for PR runs at this version, so a PR has no check mark until the GitHub App checks (#19) arrive. Merge on the
Flow run (flow.radianceph.com, pipeline `posv3-ci`, the branch's sha).

## Roll back
Re-enable the workflows (`gh workflow enable …` for both, or restore the two files), then delete the two `.flow` files (or
disable the hook) so Flow stops building too. The workflows are untouched by this change.
`flock` and the work folders are in `/srv/build/flow-posv3`; delete a stuck `…-<mode>` folder there.

## Dry run (no push)
`FLOW_POSV3_REPO_URL=file:///…/radiance-pos.git FLOW_POSV3_DRY_RUN=1 FLOW_POSV3_HOME=… FLOW_POSV3_WORK_ROOT=… FLOW_PARAM_SHA=<sha>
POSV3_PHPUNIT_PHAR=… flow-posv3-build release`. It commits to the deploy branch locally and never pushes.
`FLOW_POSV3_SKIP_MUSL=1` (dry run only) builds a glibc stand-in for a host with no musl-gcc; `FLOW_POSV3_EXPORT=<dir>` leaves the
commit's `ls-tree`. The worker cannot set these (`FLOW_` names are refused in `env`).
