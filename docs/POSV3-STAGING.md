# POS v3 staging on ribs02, and the release pipeline (plan)

Owner, 2026-11-17: "may versioning ba at pede mag rollback? pede kaya mag ka A/B deployments? like mag kaka staging
si posv3?" → "Pareho, staging muna". Research 2026-11-17 (read-only; radiance-pos origin/main, ribs02).

## Staging (first)
- **Where:** ribs02 `/srv/staging/posv3` (Hostinger layout reproduced so `deploy/activate.sh` runs unmodified),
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
  `posv3.stage.check` (200 + X-Rpos-Release per shop, sign-in, a sale → mail capture, no outbound connections);
  pipeline `posv3-staging` on every push to `deploy`. rpos-canary.sh refuses a sha staging didn't pass.

## Release pipeline (second)
stage → canary (`activate.sh $REL canary`) → soak (~24 h: php-errors, failed posv3 jobs, demo smoke) → owner
Approve → promote at night (snapshot every shop, then `activate.sh $REL current`; activate.sh already waits while a
shop is open) → post-check → alert. **Rollback** job: `activate.sh <previous REL> <line>`
(activate.sh keeps 3 releases; add `core/<line>.previous`). Data rollback = the pre-promote snapshot, owner's word.

Open owner decisions: soak length; a real shop joining canary; refresh allow-list.
