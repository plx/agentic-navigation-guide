# Issue #71 single-maintainer exception renewal

## Decision

The single-maintainer exception approved on 2026-07-27 expired on 2026-10-31.
On 2026-12-10 the maintainer, `plx`, made a new explicit decision renewing it
through 2027-06-10. The renewal does not change the exception's scope: `plx`
remains the sole repository owner, crates.io owner, and release authority,
with no backup owner, no organization, and best-effort maintenance.

This is an exception record, not a redundancy attestation.

## State at renewal

Between the original expiry and this renewal, repository CI failed closed as
designed: `issue_71_exception_expiry_is_a_fail_closed_utc_gate` failed on
every lane, and no release was published.

Every control that the original record listed as missing is still missing.
The renewal adds and verifies none of them:

- there is no backup owner or second administrator;
- no independent recovery runbook is established and no recovery drill has
  run;
- GitHub 2FA status is not verified by this repository; and
- crates.io Trusted Publishing and the protected release environment remain
  owned by issues #63 and #65.

## Changes

- `release/maintainer-continuity.toml` records `decision_date = "2026-12-10"`
  and `exception_expires_on = "2027-06-10"`; every status value is unchanged.
- `docs/maintainer-continuity.md`, `docs/release-policy.md`,
  `docs/repository-protections.md`, and `CHANGELOG.md` state the new expiry
  and the renewal.
- `tests/issue_71_maintainer_continuity.rs` pins the new record, the new
  fixed expiry boundary (active on 2027-06-10, expired on 2027-06-11), and
  the renewal statement, and still fails closed on the current UTC day after
  the new deadline.

The 2026-07-27 acceptance audit is kept unchanged as the record of the
original decision.

## Validation

On base `0077a2b6b9f7a282d206eb7dbcd5d9ef45047ba2`,
`cargo test --locked --test issue_71_maintainer_continuity` exited 101: the
fail-closed gate reported that the exception expired on 2026-10-31. After the
renewal the same command passes.
