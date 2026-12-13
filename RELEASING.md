# Releasing deadhop-client (Rust)

Releases go to [crates.io](https://crates.io/crates/deadhop-client) from a tag, through
`.github/workflows/publish.yml`, with trusted publishing, so the repository holds no crates.io
token. crates.io only offers trusted publishing for a crate that already exists, so **the first
version is published by hand**, once.

That was done for 0.1.0, and trusted publishing is set up. Every release now follows *Each
later release*. The first-release steps stay below for a new crate or a new owner.

## First release (once)

Sign in at [crates.io](https://crates.io) with the GitHub account that should own the crate, and
verify its email address in *Account Settings* (crates.io refuses to publish without one).

Create a short-lived token for the first publish in *Account Settings → API Tokens → New Token*,
with these settings:

| Setting | Value |
| --- | --- |
| Name | `deadhop-client first publish` |
| Expiration | 1 day |
| Scopes | `publish-new` only |
| Crates | `deadhop-client` |

Keep it out of the repository and out of shell history files. Publish 0.1.0 from a clean
checkout of the commit you will tag:

```sh
just check
cargo publish            # asks for the token, or: CARGO_REGISTRY_TOKEN=… cargo publish
```

Then revoke the token (*API Tokens → Revoke*), since it is no longer needed.

Set up trusted publishing on the crate's page. In *Settings → Trusted Publishing*, click *Add*
and choose GitHub:

| Field | Value |
| --- | --- |
| Repository owner | `deadhop` |
| Repository name | `client-rs` |
| Workflow filename | `publish.yml` |
| Environment | `crates-io` |

Create the `crates-io` environment on GitHub, in *deadhop/client-rs → Settings → Environments →
New environment → `crates-io`*. Under *Deployment branches and tags*, allow only tags matching
`v*`. Add required reviewers if releases should wait for a person's approval.

Tag the release with `git tag v0.1.0 && git push origin v0.1.0`. The workflow sees 0.1.0 already
on crates.io and skips the upload, so the tag records what was published.

Optionally, in the crate's *Settings*, tick *Require trusted publishing for all new versions*, so
no API token can publish this crate again. If more people should be able to manage the crate,
add `co-owners` with `cargo owner --add github:deadhop:<team>` or a user name.

## Each later release

Set `version` in `Cargo.toml` and run `cargo check` so `Cargo.lock` follows. If the JavaScript
client's rules changed, update `tests/vectors.json` first
(`node tests/gen-vectors.mjs <deadhop/js>/packages/client/dist`).

Run `just check`, and the end-to-end tests against the regtest stack (README, *Develop*). Commit,
push to `main` and wait for CI. Then tag and push with `git tag vX.Y.Z && git push origin vX.Y.Z`.

The workflow checks that the tag matches the crate version, runs fmt, clippy, the tests and
the packaging dry run, gets a short-lived token from crates.io through `id-token: write`, and
publishes. A version on crates.io is permanent. A bad one can be yanked (`cargo yank`) but not
replaced.
