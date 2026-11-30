# Releasing deadhop-client (Rust)

Releases go to [crates.io](https://crates.io/crates/deadhop-client) from a tag, through
`.github/workflows/publish.yml`, with trusted publishing: the repository holds no crates.io
token. crates.io only offers trusted publishing for a crate that already exists, so **the first
version is published by hand**, once.

The name `deadhop-client` is free on crates.io today. Nothing reserves it until the first
publish, so do the first release soon.

## First release (once)

1. **A crates.io account.** Sign in at [crates.io](https://crates.io) with the GitHub account
   that should own the crate, and verify its email address (*Account Settings*; crates.io
   refuses to publish without one).
2. **A short-lived token for the first publish.** *Account Settings → API Tokens → New Token*:
   - Name: `deadhop-client first publish`
   - Expiration: 1 day
   - Scopes: `publish-new` only
   - Crates: `deadhop-client`

   Keep it out of the repository and out of shell history files.
3. **Publish 0.1.0** from a clean checkout of the commit you will tag:

   ```sh
   just check
   cargo publish            # asks for the token, or: CARGO_REGISTRY_TOKEN=… cargo publish
   ```

4. **Revoke the token** (*API Tokens → Revoke*). It is no longer needed.
5. **Set up trusted publishing.** On the crate's page: *Settings → Trusted Publishing*, click
   *Add* and choose GitHub:

   | Field | Value |
   | --- | --- |
   | Repository owner | `deadhop` |
   | Repository name | `client-rs` |
   | Workflow filename | `publish.yml` |
   | Environment | `crates-io` |

6. **The `crates-io` environment** on GitHub: *deadhop/client-rs → Settings → Environments →
   New environment → `crates-io`*. Under *Deployment branches and tags*, allow only tags matching
   `v*`. Add required reviewers if releases should wait for a person's approval.
7. **Tag it:** `git tag v0.1.0 && git push origin v0.1.0`. The workflow sees 0.1.0 already on
   crates.io and skips the upload, so the tag records what was published.
8. Optionally, in the crate's *Settings*, tick *Require trusted publishing for all new
   versions*, so no API token can publish this crate again.
9. Add `co-owners` if more people should be able to manage the crate:
   `cargo owner --add github:deadhop:<team>` or a user name.

## Each later release

1. Set `version` in `Cargo.toml` and run `cargo check` so `Cargo.lock` follows. Update
   `tests/vectors.json` first if the JavaScript client's rules changed
   (`node tests/gen-vectors.mjs <deadhop/js>/packages/client/dist`).
2. `just check`, and the end-to-end tests against the regtest stack (README, *Develop*).
3. Commit, push to `main`, wait for CI.
4. Tag and push: `git tag vX.Y.Z && git push origin vX.Y.Z`.

The workflow checks that the tag matches the crate version, runs fmt, clippy, the tests and
the packaging dry run, gets a short-lived token from crates.io through `id-token: write`, and
publishes. A version on crates.io is permanent; a bad one can be yanked (`cargo yank`) but not
replaced.

After the first release, change the README's install line to `cargo add deadhop-client`, and
add the crates.io and docs.rs badges:

```md
[![crates.io](https://img.shields.io/crates/v/deadhop-client?style=for-the-badge)](https://crates.io/crates/deadhop-client)
[![docs.rs](https://img.shields.io/docsrs/deadhop-client?style=for-the-badge)](https://docs.rs/deadhop-client)
```
