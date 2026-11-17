# POS v3 staging on ribs02, and the release pipeline (plan)

Owner, 2026-11-17: "may versioning ba at pede mag rollback? pede kaya mag ka A/B deployments? like mag kaka staging
si posv3?" → "Pareho, staging muna". Research 2026-11-17 (read-only; radiance-pos origin/main, ribs02).

## Staging (first)
- **Where:** ribs02 `/srv/data/staging/posv3` (Hostinger layout reproduced so `deploy/activate.sh` runs unmodified),
  user `posv3stg`, own `posv3-staging-fpm.service` (`IPAddressDeny=any`, `IPAddressAllow=127.0.0.0/8`,
  `sendmail_path=/bin/false`, ProtectSystem=strict), Caddy on 127.0.0.1:18400, tailnet only through
  `tailscale serve --https=8444` → `https://ribs02.tail188e40.ts.net:8444/<slug>/`.
- **Data:** the nightly copies ribs02 already pulls (`/srv/data/backups/posv3/<slug>/daily/*.sqlite.zst`, 24 shops,
  02:00 Manila snapshot, pulled 03:30). Refresh timer 04:10 Manila: decompress → staging `.env` → sanitize →
  `tools/migrate.php` of the staging release (a nightly "migrations on real data" test) → integrity check → swap.
- **Nothing goes out:** no `run/flow.json`, `run/live-hub.json`, `run/keys/*` (Flow, IAM, Google, Academy off);
  `.env` `RPOS_MAIL_CAPTURE` (receipts/invoices become .eml files); a new `ENCRYPTION_KEY` (production SMTP and
  Mailchimp secrets no longer decrypt) and the sanitizer blanks them; reCAPTCHA off; push tokens cleared; IAM tables
  and retired state cleared. The kernel egress block is the backstop. No BIR/payment API exists in POS v3.
- **Sanitizer:** every password except `super` reset to one staging password; contact fields masked
  (`p<id>@staging.invalid`, `0900…`, addresses blank); company name prefixed "STAGING · ".
- **Small POS v3 PR:** `RPOS_STAGING=1` (forces mail capture, skips the News fetch, shows a STAGING ribbon),
  `tools/staging-sanitize.php` + test, `deploy/staging-*.sh`.
- **Flow:** ribs02 jobs `posv3.stage.deploy` (sha → deploy-branch tree → activate.sh), `posv3.stage.refresh`,
  `posv3.stage.check` (200 + X-Rpos-Release per shop, sign-in, a sale → mail capture, no outbound connections),
  through `deploy/ribs02/flow-posv3`: the deploy runs as `ghrunner` (downloads with its own token into
  `/srv/data/staging/posv3-incoming`, which `posv3stg` only reads); refresh and check run as `posv3stg` and only start
  their network-blocked units, so no staging code ever runs outside a unit and `posv3stg` reads no secret;
  pipeline `posv3-staging` on every push to `deploy`. rpos-canary.sh refuses a sha staging didn't pass.

## Release pipeline (second)
stage → canary (`activate.sh $REL canary`) → soak (~24 h: php-errors, failed posv3 jobs, demo smoke) → owner
Approve → promote at night (snapshot every shop, then `activate.sh $REL current`; activate.sh already waits while a
shop is open) → post-check → alert. **Rollback** job: `activate.sh <previous REL> <line>`
(activate.sh keeps 3 releases; add `core/<line>.previous`). Data rollback = the pre-promote snapshot, owner's word.

Open owner decisions: soak length; a real shop joining canary; refresh allow-list.

## Safety rules (PM review, 2026-11-17)
**Backups are read-only to staging.** `deploy/staging-refresh.sh` only reads `/srv/data/backups/posv3` (`zstd -dc` into a
temp file inside the staging tree, then a rename into place). It never deletes, moves, renames or writes anything under
the backups; only staging copies (`tenants/<slug>/pos.sqlite*`, `.env`) are replaced. A shop's newest daily copy must be
from today (Manila); if not, that shop fails loudly (`fail` in status.json, the old staging file stays, non-zero exit).
Radiance ID is off in every staging shop whatever the copied `.env` says (`RADIANCE_ID=off`, and `RPOS_STAGING=1`
forces it off in code); the sanitizer empties the Radiance ID cache tables and replaces every `!radiance-id` marker.
Staging lives on `/srv/data/staging/posv3` (not the root LV). Staging deploys use the real `activate.sh` with
`RPOS_STAGING_DEPLOY=1`, which skips the shops-closed guard only where `<home>/STAGING` exists, and leave
`core/current.previous` for the Rollback job. The refresh unit, php-fpm and the staging scripts all run with
`IPAddressDeny=any` / `IPAddressAllow=127.0.0.0/8`.
