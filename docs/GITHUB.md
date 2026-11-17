# Flow and GitHub: the GitHub App (radiance-flow#22)

Owner, 2026-11-18: "nasaan yung repository setup page / integration?", "pede ba oauth app nalang si flow kay github?",
then **GitHub App** (one click in Flow, install on the org, pick the repos). It replaces the personal tokens.

## What the App can do

| Permission | Why |
| --- | --- |
| contents: read | read `.flow/*.yml` at a sha, and `uses: checkout` |
| metadata: read | required by GitHub |
| pull_requests: read | the changed files of a PR (path filters), the open PR list on the repo page |
| checks: write | one Check Run per pipeline run |
| statuses: write | commit statuses for the failed-to-start error, and the fallback |

Events: `push`, `pull_request`, `installation`, `installation_repositories`, `check_run`, `check_suite` to
`https://flow.radianceph.com/hooks/github-app` (one webhook for every installed repo, no per-repo setup).

Not granted: contents write. Flow's **online edit** of a repo pipeline commits with the App first; GitHub refuses
(read only), so the personal token commits until the owner raises the App's contents permission to write (GitHub then
asks the org owner to accept it on the App's page). Same for `uses: release` (see "Tokens in steps").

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

## Tokens in steps

`uses: checkout` renders `${{ secrets.github }}`. Flow now also gives every run `${{ secrets.github_app }}`: the
installation token for the run's repo, or the personal `github` secret when the App does not cover it. `github` itself
becomes the installation token only when no personal `github` secret is configured, so pipelines that create releases
with the personal token keep working.

## Retire the personal tokens

1. Every repo with `.flow` shows on Repositories (installed on the App, "Webhook OK").
2. Change `secrets.github` to `secrets.github_app` in checkout steps (works for both until the end).
3. Raise the App's contents permission to write if you still want online edits and releases, then accept it on GitHub.
4. Delete the per-repo hooks on GitHub and in Flow (Webhooks page); remove `github_token_file` from flow.toml and
   the secret `github`; restart Flow. Repositories then drops its "personal token still set" note.

## Config (flow.toml)

`github_app_dir`, `github_org` (default Radiance-Philippines), `github_app_url` (default https://flow.radianceph.com;
the manifest's url, webhook and redirect are built from it). Existing `github_token_file` stays valid.
