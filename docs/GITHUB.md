# Flow and GitHub: the GitHub App (radiance-flow#22)

Owner, 2026-11-18: "nasaan yung repository setup page / integration?", "pede ba oauth app nalang si flow kay github?",
then **GitHub App** (one click in Flow, install on the org, pick the repos). It replaces the personal tokens.

## What the App can do

| Permission | Why |
| --- | --- |
| contents: write | read `.flow/*.yml` at a sha, `uses: checkout`, online edits of a repo pipeline, and (cut down to read or write on one repo) the tokens for jobs |
| metadata: read | required by GitHub |
| pull_requests: read | the changed files of a PR (path filters), the open PR list on the repo page |
| checks: write | one Check Run per pipeline run |
| statuses: write | commit statuses for the failed-to-start error, and the fallback |

Events: `push`, `pull_request`, `check_run`, `check_suite` to `https://flow.radianceph.com/hooks/github-app` (one
webhook for every installed repo, no per-repo setup). `installation` and `installation_repositories` come to every App
without asking; GitHub refuses them in the manifest's `default_events` ("Default events unsupported", 2026-11-18).

Not granted: Workflows, Actions, Administration, Secrets or anything else. Contents is **write** since #28 (the
manifest asks for it; an App created earlier has read, so the org owner must accept the raised permission on the
App's page, which GitHub asks for). Flow's own calls (reads, checks, statuses) never use more than they need: the
full installation token (every installed repo, every permission above) is only used by the Flow server itself (statuses,
check runs, the PR file list, reading `.flow`). Anything a pipeline can render is cut down: `secrets.github_app` is a
token for the run's repo alone with `contents: read`, and a job's token is cut down to one level (see "Tokens for jobs"). Flow's **online edit** of a repo pipeline commits with the App first and the personal token
only if the App is refused.

## Create and install it (owner only)

1. flow.radianceph.com, **Repositories**, **Connect GitHub**, **Continue to GitHub**.
2. GitHub shows "Create GitHub App for Radiance-Philippines", press **Create**. (The name "Radiance Flow" must be free
   on GitHub; if it is not, GitHub asks for another and the flow still works.)
3. GitHub sends you back to Flow, which keeps the App's id, keys and secrets and shows **GitHub App created**.
4. Press **Install on more repositories**, choose Radiance-Philippines, pick the repositories, **Install**.
5. GitHub returns to Repositories; the `installation` webhook lists the repos (or press **Refresh from GitHub**).

Each repo shows its setup: "No .flow folder yet", "Webhook OK" (with the last event time) or "No event yet". Click a
repo for its `.flow` pipelines, the last runs on the default branch and the open PRs with Flow's check state.

## Token handling

- Stored in `github_app_dir` (default `/var/lib/radiance-flow/github-app/`, mode 0700, owned by the service user):
  `app.json` (id, slug, client id, not secret), `private-key.pem`, `webhook_secret`, `client_secret`, all 0600.
  TODO(#21): move the three secrets into the encrypted secrets store.
- Never logged, never sent to the browser (`Github/GetApp` has app id, slug and URLs only), never in an error.
- The manifest `state` is one-time and expires in 10 minutes (only its SHA-256 is kept). Connect is refused while an
  App exists; to start over, remove the directory and restart Flow.
- Calls to GitHub use an App JWT (RS256, `iat` now-60 s, `exp` now+9 min) to ask for an **installation token**
  (1 hour), cached until 5 minutes before it expires. A repo is mapped to its installation from the installed list
  (webhooks, Refresh) or `GET /repos/{repo}/installation`; "not covered" answers are remembered for 5 minutes.
- Which credential a call uses: the App's installation token if the App covers the repo, else `github_token_file`,
  else the call fails with "no GitHub App installation or token covers <repo>".
- `POST /hooks/github-app`: `X-Hub-Signature-256` with the App's webhook secret, each `X-GitHub-Delivery` once (a
  replay is 409). Per-repo hooks (`/hooks/<id>`) keep working; a push or PR seen by both makes one run (same request id).

## Check Runs

For PR runs and push runs of repo pipelines, one Check Run `flow/<pipeline>` per run: created `queued`, `in_progress`
once it runs, `completed` with `success`, `failure` or `cancelled`, an output title and a steps table, and a
`details_url` to the run in Flow. Each rung is posted once (table `gh_check_runs`), retried after 5 and 30 minutes
if GitHub is down, and swept after a restart. A repo the App does not cover keeps commit statuses (PR runs only).

## Which branch saves a pipeline (radiance-flow#33)

A pipeline's saved definition comes from the default branch only; other branches run their own copy without saving
it. A push to a feature branch therefore never changes what a manual run uses (see docs/STEPS.md, "Repo pipelines").

## Tokens in steps

`uses: checkout` renders `${{ secrets.github }}`. Flow now also gives every run `${{ secrets.github_app }}`: the
token for the run's repo alone, `contents: read`, `pull_requests: read` and `metadata: read` (never the full installation token, because the App
has contents write and a branch push can render this into a `run:` env), or the personal `github` secret when the App does
not cover it. `github` itself becomes that read token only when no personal `github` secret is configured, so pipelines that create releases
with the personal token keep working.

## Tokens for jobs (radiance-flow#28)

A pipeline `job:` step with `github_token: read | write` gets a token made for that one attempt: the App's installation
token asked for with `{"repositories":["<repo name>"],"permissions":{"contents":"<level>","metadata":"read"}}`, so it
is good for one repository and one permission for about an hour. It replaces a personal token in a shared home
directory. The App's key stays on the Flow server; the token goes to the machine runner in the lease, is written to a
private file for the job (`FLOW_GITHUB_TOKEN_FILE`), and is deleted with the job. Never on pull request runs; `write`
only on runs of the repository's default branch; the worker's `worker.toml` says per job the most it may get. The
rules, the failure messages and the worker side are in docs/STEPS.md section 8. Jobs' tokens are cached apart from the
full-scope token above (per installation, repository and level, renewed 5 minutes before expiry).

What the read-only `secrets.github_app` cannot do: `uses: checkout` only reads and works. `uses: release` creates releases and
needs a write token: give it the personal `github` secret until a release moves to a `job:` step with `github_token: write`.
The diff-coverage step reads `GET /repos/{repo}/pulls/{n}/files`, which needs *Pull requests: read*, so the step token
has it too. A job's token never does.

A mint that fails is retried through the job's normal backoff only when waiting can help: a network error, a GitHub 5xx or
429, or a rate limit (including a secondary one). No App, a repository it does not cover, 401, 403, 404 and 422 fail the
attempt for good, with a message that names the repository.

## GitHub's REST best practices (issue #25)

Every call Flow makes to GitHub (App, installation and personal token; the `release` step too) goes through one
client, `crates/ghclient`, which follows
[GitHub's best practices](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api?apiVersion=2026-03-10):

- one queue per credential (`app:<installation>`, `app-jwt`, `personal`, `step:<token digest>`): calls of one
  credential never overlap, and at least 1 s separates two `POST`/`PATCH`/`PUT`/`DELETE`;
- `retry-after` is honoured; an empty `x-ratelimit-remaining` waits until `x-ratelimit-reset`; any other limit answer
  waits at least a minute and repeated ones double (4 in a row, then the call fails and says until when); nothing is
  sent for a limited credential;
- conditional `GET`s (`etag` / `last-modified`, a bounded in-memory LRU per credential and URL; a 304 reuses the body),
  never on writes; `x-poll-interval` is honoured; parameters are always sent in the same order;
- a 301 is remembered, a 302/307 is one-off; the token is only sent to the host it was meant for;
- lists are paged by the `Link` header only; URLs are not built from other URLs;
- a 5xx is retried twice with backoff, a 4xx never; a `GET` that keeps failing is not repeated for a minute; a repeated
  404 is logged once as a possible auth problem and rechecked after 15 minutes (the admin's Refresh skips the pause);
- every call sends `Accept: application/vnd.github+json`, `X-GitHub-Api-Version: 2026-03-10` and
  `User-Agent: radiance-flow`.

The last `x-ratelimit-*` values of each credential are on the Repositories page (the App panel, "Rate limit").

## Retire the personal tokens

1. Every repo with `.flow` shows on Repositories (installed on the App, "Webhook OK").
2. Change `secrets.github` to `secrets.github_app` in checkout steps (works for both until the end).
3. The App's contents permission is write (#28); accept the raised permission on GitHub if the App is older. Jobs that push or release use `github_token: write` instead of a personal token.
4. Delete the per-repo hooks on GitHub and in Flow (Webhooks page); remove `github_token_file` from flow.toml and
   the secret `github`; restart Flow. Repositories then drops its "personal token still set" note.

## Config (flow.toml)

`github_app_dir`, `github_org` (default Radiance-Philippines), `github_app_url` (default https://flow.radianceph.com;
the manifest's url, webhook and redirect are built from it). Existing `github_token_file` stays valid.
