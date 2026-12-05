# Releasing

## What counts as breaking

Anything that can stop a working setup from working after an upgrade:

- config: a key removed, renamed or with a changed meaning or default
- HTTP API: a route, request body or response field removed or changed
  (adding fields is fine)
- CLI: a command or flag removed or renamed, or output that scripts parse
- metrics: a metric or label renamed or removed (it breaks dashboards and alerts)
- database: a migration that isn't purely additive (see below), or any edit
  to a migration that has been released
- the game server protocol (`/server_api`, `/shutdown`, `/update`)

`tests/compat_v1.rs` checks all of the above against what 1.0.0 shipped and
runs in CI. When it fails, the change is breaking: keep the old behaviour next
to the new one, or label the PR `breaking` and hold it for the next major.
Within 1.x, only ever add to its expectations. For 2.0, copy it to
`compat_v2.rs` pinned to 2.0.0.

## Migrations

Since 1.1, cerberus skips migrations it doesn't know, so an older 1.x keeps
running on a database a newer 1.x has migrated, as long as the newer
migrations only add things. Within a major version a migration may only:

- `CREATE TABLE` or `CREATE INDEX` (not `UNIQUE`: it can reject rows an older
  version inserts)
- `ALTER TABLE … ADD COLUMN`, nullable or with a `DEFAULT`

Anything else (drop, rename, unique constraint, rewriting data) is breaking.
`tests/compat_v1.rs` checks every unreleased migration against these rules
and refuses new migrations dated before the last released one.

1.0.0 doesn't skip unknown migrations: downgrading is supported back to 1.1.

## While merging

Label each PR: `breaking`, `enhancement` or `bug`. The label decides the
section it lands in in the release notes; anything else goes under "Other
changes", and `skip-changelog` leaves it out.

## Cutting a release

1. Pick the version from what was merged since the last release:
   any `breaking` → major, any `enhancement` → minor, otherwise patch.
2. Bump `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows.
   If the release adds migrations, append each one's name and
   `sha256sum` to `RELEASED_MIGRATIONS` in `tests/compat_v1.rs`, so it can
   never be edited afterwards. Merge that to master.
3. Tag the merged commit and push the tag:

   ```bash
   git tag -s v1.2.0 -m v1.2.0
   git push origin v1.2.0
   ```

The publish workflow checks the tag against `Cargo.toml`, pushes the image
tags (`1.2.0`, `1.2`, `1`, `latest`) and creates the GitHub release with notes
grouped by label. Edit the release afterwards to add upgrade steps for a
breaking change.

For a release candidate, tag `v1.2.0-rc.1` with `Cargo.toml` at
`1.2.0-rc.1`. That publishes only `:1.2.0-rc.1` and marks the release as a
pre-release, so nobody on `:1` or `:latest` gets it.
