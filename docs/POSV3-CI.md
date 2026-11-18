# POS v3 CI and release build on Flow (radiance-flow#26)

GitHub Actions is stopped for the org (billing), so radiance-pos's two workflows move to Flow, built on ribs02.

**The rule: the user that can reach GitHub never runs repo code, and the user that runs repo code never reaches GitHub.**
A pushed branch's PHPUnit, npm and cargo code runs as `posv3ci`, which has no token. `posv3git` has the token and only runs
git and curl.

| GitHub Actions | Flow pipeline (radiance-pos `.flow/`) | steps (jobs on ribs02) |
|---|---|---|
| `ci.yml` (every push and PR) | `ci.yml` = `posv3-ci`, push to any branch | `fetch` (`posv3.fetch-ci`, posv3git, read token) then `ci` (`posv3.ci`, posv3ci) |
| `deploy.yml` (push to main) | `release.yml` = `posv3-release`, push to main | `fetch` (`posv3.fetch-release`, posv3git, read) then `build` (`posv3.build`, posv3ci) then `push` (`posv3.push`, posv3git, write) |

Files in this repo: `deploy/ribs02/flow-posv3-build` (one wrapper, five fixed modes), `worker.posv3-build.toml` (the five jobs),
`install-posv3-build-deps.sh` (root), `deploy/posv3-pipelines/.flow/{ci,release}.yml` (copied into radiance-pos),
`test-flow-posv3-build.sh` (the dry-run harness) and the tests `the_ribs02_posv3_build_jobs_parse` and
`the_ribs02_github_token_levels` (worker) and `crates/pipelines/tests/posv3_pipelines.rs`.

## What runs where
- The token is the run's own GitHub App installation token (Flow cuts it to radiance-pos and `contents`: `github_token: read`
  on the fetch steps, `write` only on `push`, only on a run from the default branch). The worker leaves it in a 0600 file owned
  by the job user and names it in `FLOW_GITHUB_TOKEN_FILE`; the wrapper's git reads it only through `GIT_ASKPASS`. Never
  argv, URL or env. No token file is installed for any user. A `posv3git` job without it stops with
  "no GitHub token for this job". The `posv3ci` jobs have no `github_token` key and get none.
- **Folders** (the install script makes them; the worker starts each job with its user's primary group only, so groups are
  not shared by membership): `/srv/build/flow-posv3` (posv3git:posv3ci 2750) holds the bare mirror `mirror.git`, which
  posv3ci reads over `file://` by group (safe.directory passed through `GIT_CONFIG_COUNT`); `/srv/build/flow-posv3-ci`
  (posv3ci 750) holds the work folders and, in `home/`, posv3ci's rust, cargo registry and npm cache;
  `/srv/build/flow-posv3-out` (posv3ci:posv3git 2750) holds one `<sha>.bundle` and `<sha>.status` per release build,
  which posv3git reads. `/var/lib/posv3git` is posv3git's home (no secret in it).
- **fetch-ci** puts exactly the sha in the mirror (`refs/flow/sha/<sha>`). **ci** (posv3ci) does a shallow fetch of that ref
  from the mirror, then, as GitHub's ci.yml did: `php -l` of every file, `npm ci --ignore-scripts`, `tools/build-js.sh --check`,
  PHPUnit 11.5.58 (pinned phar, `POSV3_PHPUNIT_PHAR`). Outputs `ok`, `tests`, `failures`.
- **fetch-release** fetches main in full and deploy at depth 1 into the mirror, refuses a sha that is not an ancestor of main,
  and marks the sha for skipping (`refs/flow/skip/<sha>`) if deploy already has a release of a newer commit.
- **build** (posv3ci) takes the sha and the deploy tip from the mirror and does what deploy.yml did: report tests and the static
  musl `rpos-report` (`file` must say static), the checks, the `cp -a` release tree, minified JS and CSS, `public/build.txt`,
  `vat-exempt-index.php`, `asset-hashes.php`, the required-files test, then a commit `Release <sha7>: <subject>` by
  `Radiance Flow <flow@radianceph.com>` on the deploy tip (orphan if there is none), written as
  `git bundle create <sha>.bundle deploy ^<tip>`. It never pushes and holds no token. Nothing changed: `changed=false` and
  push does nothing. One build at a time (`flock` on `/srv/build/flow-posv3-ci/.release.lock`).
- **push** (posv3git) copies the bundle, runs `git bundle verify`, fetches only `refs/heads/deploy` of it into the mirror
  and checks: exactly one new commit whose parent is the current origin/deploy (else "deploy moved: run again", or a quiet
  skip if deploy already has a newer release), the message is exactly `Release <sha7>: <subject of the main commit>`,
  author and committer are Radiance Flow, the tree is not the tip's, and the sha is still an ancestor of main. It never checks
  out the tree. Then it pushes fast-forward. Outputs `release_commit`, `rel_sha7`, `changed`, `version`, `release_url` (the last two: see "Version, tag and GitHub Release").
- **The only push the wrapper makes** is `git push --porcelain origin <40 hex>:refs/heads/deploy`. GitHub Free has no branch
  protection, so a contents:write token could otherwise push main: the refspec is asserted to match exactly that shape (no `+`,
  no other ref, no tag, no `--all`/`--mirror`) before git runs, and the porcelain report must name exactly that one ref,
  accepted. Anything else is refused with nothing pushed (the harness tries main, a tag, a forced refspec and a two-ref refspec).
- Lock files: the build lock is in posv3ci's folder and the mirror lock (fetches and push) in posv3git's, because a lock
  cannot be held across two users' jobs. A build that started on a deploy tip which a push then moved makes `push` say
  "deploy moved, run again": run the pipeline again.
- Same environment as GitHub's runner: `TZ=UTC`, `LANG=C.UTF-8`, PHP 8.5 and Node 24 from the ribs02 packages. PHPUnit's temp is
  in `/var/tmp` (removed after), not in the work folder: `tools/seed-demo.php` treats anything under `/srv/build` as a copy
  and `SeedDemoTest` expects a shop file to be refused (GitHub's temp is `/tmp`).
- Timing (ribs02, nice 19, shared disk): PHPUnit alone is 8 to 9.5 minutes (2480 tests), a release about 25 minutes.
- Rust: posv3ci has its own copy of ghrunner's `~/.rustup` and `~/.cargo/bin` (no new trust root) and its own registry; every run
  compiles from scratch in a per-run target dir.

## Switch on (the orchestrator)
1. On ribs02 as root: `sudo bash deploy/ribs02/install-posv3-build-deps.sh` (users, folders, rust copy, musl, PHPUnit). It
   installs no token. Install the wrapper `install -m 755 -o root deploy/ribs02/flow-posv3-build /opt/radiance-flow/`, append
   `deploy/ribs02/worker.posv3-build.toml` to `/etc/radiance-flow/worker.toml` and restart the worker. This needs the Flow
   with the GitHub App token (`github_token` on steps and jobs); the old Flow does not know the key.
2. Copy `deploy/posv3-pipelines/.flow/ci.yml` and `release.yml` into radiance-pos `.flow/` (PR to main).
3. Webhook on radiance-pos (or the GitHub App covering the repo): **Pushes**, with no `ref equals refs/heads/main` filter
   because `ci.yml` needs every branch.
4. Push a branch: `posv3-ci` must pass. Merge to main: `posv3-release` must leave `Release <sha7>: …` on `deploy`
   (compare with the last GitHub one: same files, only `build.txt`, `asset-hashes.php` and `bin/rpos-report` differ).
5. Then switch GitHub off: delete `.github/workflows/ci.yml` and `deploy.yml` in one PR, or `gh workflow disable` both.
   Never leave both on: two builders push to `deploy`.

## Statuses and pull requests
Flow refuses `job:` steps on pull requests ("job steps don't run on pull requests", STEPS.md section 5), so `ci.yml` has no
`pull_request` trigger. A PR branch is tested when it is pushed. At main 31797b9 a push run of a repo pipeline posts the commit
status `flow/posv3-ci` on the pushed sha too (`pull_request || trigger.starts_with("repo:")`, crates/core/src/pipeline.rs), so
once that Flow is deployed a PR shows the status on its head sha. At 3b372d9 (live before that) it does not: merge on the Flow run.

## Roll back
Re-enable the workflows (`gh workflow enable` for both, or restore the two files), then delete the two `.flow` files (or disable
the hook) so Flow stops building too. The workflows are untouched by this change. A stuck work folder:
`/srv/build/flow-posv3-ci/<sha7>-<mode>`; the mirror can be deleted any time (`/srv/build/flow-posv3/mirror.git`, it is refetched).

## Dry run (no users, no token, no GitHub)
`deploy/ribs02/test-flow-posv3-build.sh ci|release|guards` on ribs02 as an ordinary user: both "users" are that account with
different folders and the remote is a local bare repo (`POS_SRC=<radiance-pos clone> D=<scratch> PHPUNIT=<phar>`). The
`FLOW_POSV3_*` overrides it uses are refused unless the remote is `file://`, and the worker cannot set them (`FLOW_` names are
refused in a job's env). `FLOW_POSV3_SKIP_MUSL=1` builds a glibc stand-in on a host without musl-gcc.

## Version, tag and GitHub Release (radiance-flow#32)
Every main build gets a version `YYYY.MM.DD.N`, a git tag `v<version>` and a GitHub Release on radiance-pos.
- **The version is assigned by `push`, and only there.** `fetch-release` and `build` know nothing of it (no param, no output):
  a version taken at fetch time or build time could be given twice, because `build` does not hold the mirror lock, so a merge
  fetched while an earlier build is still running would read the tags before that build's Release exists. `push` holds the
  mirror lock, so it assigns the number on the one path that really pushes, after the "same tree" and "newer release" checks:
  `YYYY.MM.DD.N` with today's date in Asia/Manila (UTC+8, no DST) and `N = 1 + max(...)` of the highest N among the remote tags
  `refs/tags/vYYYY.MM.DD.*` (`git ls-remote --tags origin`; peeled lines and non-numeric tails ignored) and the N in the
  `VERSION` blob of the current deploy tip when that is of the same day (read with `git cat-file blob` as data; this covers a
  push that moved deploy but whose Release failed, so its tag does not exist).
- **VERSION in the tree.** `push` builds the release tree from the checked orphan tree plus one blob, `VERSION` (one line, the
  version), with git plumbing only (`hash-object -w`, a temporary `GIT_INDEX_FILE` in its work folder, `read-tree`,
  `update-index --cacheinfo`, `write-tree`; nothing is checked out, no repo code runs) and commits that tree on the tip with the same
  message, author and date as before. The "same tree" check compares the orphan tree with the tip's tree minus `VERSION`
  (same plumbing, `update-index --index-info` with mode 0), so a rebuild of what is on deploy still pushes nothing. POS reads
  `VERSION` for its footer.
- **The Release.** After the deploy push, and only when it changed deploy, `push` calls
  `POST /repos/Radiance-Philippines/radiance-pos/releases` with `tag_name: v<version>`, `target_commitish: <the new deploy commit>`,
  `name: "POS v3 <version>"` and the notes. It is a curl call, not a git push: the refspec rule above is unchanged (only
  `refs/heads/deploy`; the tag is made by GitHub from the Release). The token is read from `$FLOW_GITHUB_TOKEN_FILE` and goes to
  curl through its config on stdin (`curl -K -`), never argv or env; headers `User-Agent: radiance-flow` and
  `X-GitHub-Api-Version: 2026-03-10`. `push` always emits `version=` and `release_url=` (both empty when nothing was pushed, so
  the pipeline's outputs always resolve). If the tag exists (422 `already_exists`) the job fails with
  `v<version> already exists: deploy is already pushed (<sha7>), no release was created`; any other failure of the call says the
  same about deploy, and the next push reads the version from the tip's `VERSION` and goes on with the next number.
- **The notes.** `Built from <sha7> (main)`, then one line per PR merged on main's first-parent history between the previous
  release's main commit (the deploy tip's `Release <sha7>:` subject, resolved in the mirror, read by `push` before it pushes; exclusive) and the built sha (inclusive): `- #N <title>` from the merge commit's
  `Merge pull request #N from ...` subject and the first line of its body (a squash subject `Title (#N)` also counts), then one
  `Closes #n` line for every `closes|fixes|resolves #n` in the commits of that range. No previous release: only the first line.
- **Backfill (once, by hand).** `deploy/ribs02/posv3-backfill-releases.sh [--dry-run] [--repo <clone>] --token-file <file>` reads
  `<version> <deploy_commit> <main_sha> <prev_main_sha|->` lines on stdin, resolves the full shas with git and creates the same
  Releases with the same notes (same functions; the harness compares the two request bodies byte for byte). `--dry-run` prints each
  request and sends nothing. The four builds of 2026-11-18, oldest first, from a radiance-pos clone with `origin/main` and
  `origin/deploy` fetched:
  ```
  2026.11.18.1 2120a9b fa692e9 -
  2026.11.18.2 6db7256 81ef22f fa692e9
  2026.11.18.3 177c509 31d7ecb 81ef22f
  2026.11.18.4 f8e289e 1a25279 31d7ecb
  ```
  Run it with `--dry-run` first. A tag that exists is reported and skipped; the exit status is 1 if any line failed. Needs a token
  that may create releases on radiance-pos; it is not part of the worker install and is never run by a job.
- **Tests.** The stub of `test-flow-posv3-build.sh` (`FLOW_POSV3_TEST_API`, honoured only for a `file://` remote) records each
  request, answers 201, 422 or 500, and tags the local origin on a 201 as GitHub does. `release` runs a real build and push and
  checks the version from fake tags, `VERSION` in the pushed tree (the bundle's tree plus exactly that path), the request and the PR
  lines against git; `version` (no build, crafted bundles) checks two merges fetched before either push getting `.1` and `.2`, a
  failed Release POST followed by the next push, the same tree again, and a new day starting at `.1`; `guards` adds the push checks
  and the 422; `notes` checks the backfill script on a synthetic repo with known merges and its POST against the stub.
