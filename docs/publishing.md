# Publishing the crates

This guide publishes the 15 crates of this workspace to crates.io. Part 1 is the first release, 0.1.0. Part 2 is every release after that. Part 3 moves the publish to GitHub Actions. Written 2026-11-24, for Cargo 1.90 and newer.

All crates share one version number, set in `[workspace.package]` in the root `Cargo.toml`. Each release publishes all crates, also the crates without changes. The playgrounds have `publish = false` and stay out of crates.io.

## The publish order

crates.io accepts a crate only when its dependencies are already on crates.io. `cargo publish --workspace` finds this order without help. You need the order only when you publish crates one by one. Crates on the same line do not depend on each other.

1. `flareapp-otlp`, `flareapp-macros`
2. `flareapp-core`
3. `flareapp-backtrace`, `flareapp-tracing`, `flareapp-log`
4. `flareapp-panic`, `flareapp-anyhow`, `flareapp-web`, `flareapp-sqlx`, `cargo-flareapp`
5. `flareapp-tower`, `flareapp-actix`, `flareapp-reqwest`
6. `flareapp`

`cargo-flareapp` is on line 4 because its tests use `flareapp-backtrace`, and the published manifest keeps that dev-dependency. The dev-dependency of `flareapp-macros` on `flareapp` has no version, so Cargo removes it on publish.

## Rules of crates.io that change the plan

- A new crate uses the limit for new crates: 5 crates at once, then 1 crate every 10 minutes. The first release publishes 15 new crates, so it takes about 100 minutes.
- A new version of an existing crate uses a higher limit: 30 crates at once, then 1 crate every minute. Later releases fit in one run.
- A published version is permanent. You cannot publish the same version again, also not after a yank.
- crates.io cannot rename a crate. You can delete a crate in the first 72 hours after you publish it.
- `cargo publish --workspace` is not atomic. If one crate fails, the crates before it stay published.

## Part 1: the first release

### 1. Prepare the repository

Make these changes in one pull request, and merge the pull request when CI passes:

1. In `README.md`, replace the `git` dependency in "Installation" with `flareapp = "0.1"`. Every crate ships this README, so crates.io shows the README on the page of each crate.
2. Add this table to the `Cargo.toml` of `flareapp`, `flareapp-tower` and `flareapp-sqlx`:

   ```toml
   [package.metadata.docs.rs]
   all-features = true
   ```

   docs.rs builds only the default features. Without this table, docs.rs does not show `flareapp::tracing`, `flareapp::tower` and the other integrations.
3. Optional: add a copy of `LICENSE.md` to each crate folder. The packages do not include the root `LICENSE.md` now.

### 2. Prepare your crates.io account

1. Log in to <https://crates.io> with your GitHub account.
2. In "Account Settings", add your email address and confirm the email address. crates.io refuses a publish from an account without a confirmed email address.
3. Make sure that each crate name in the publish order is free. Open `https://crates.io/crates/<name>` for each name.
4. In "API Tokens", create a token with the scopes `publish-new` and `publish-update`. Add the crate scopes `flareapp*` and `cargo-flareapp`. Set an expiry date of a few days.
5. Run `cargo login` and paste the token.

### 3. Ask for a higher limit for new crates

This step is optional. Without a higher limit, you publish in batches in step 5, which takes about 100 minutes.

Some days before the release, send an email to help@crates.io. Ask for a temporary limit of 15 new crates for your crates.io user, and list the crate names. The crates.io team can set a limit per user with an end date.

### 4. Do a dry run

Run these commands in the root of the repository:

```sh
git switch main
git pull
cargo publish --workspace --exclude '*-playground' --dry-run
```

The dry run builds all 15 crates together, as if they are already on crates.io. It uploads nothing. Make sure that the output lists the 15 crates and ends without an error. Cargo refuses to publish when the working tree has changes that are not committed.

### 5. Publish

If crates.io gave you a higher limit in step 3, publish all crates with one command:

```sh
cargo publish --workspace --exclude '*-playground'
```

If you have the default limit, publish in batches. First, publish the 5 crates that the limit allows at once:

```sh
cargo publish -p flareapp-otlp -p flareapp-macros -p flareapp-core -p flareapp-backtrace -p flareapp-tracing
```

Then publish the other 10 crates, one crate every 10 minutes. Run this loop in bash or zsh:

```sh
for crate in flareapp-log flareapp-panic flareapp-anyhow flareapp-web flareapp-sqlx \
    cargo-flareapp flareapp-tower flareapp-actix flareapp-reqwest flareapp; do
  sleep 600
  cargo publish -p "$crate" || break
done
```

If a publish fails with status 429, the error gives a time. Wait until that time, and start the loop again without the crates that are already published.

### 6. After the publish

1. Make sure that each crate page on crates.io shows version 0.1.0.
2. Make sure that docs.rs built the documentation. Open <https://docs.rs/crate/flareapp/0.1.0/builds>. docs.rs can need some hours when its queue is long.
3. Make sure that the crates work for a user. Outside this repository, run `cargo new try-flare`. In the `try-flare` folder, run `cargo add flareapp` and `cargo build`.
4. Run `cargo install cargo-flareapp`. Make sure that `cargo flareapp --version` prints the new version.
5. Tag the release, and create a GitHub release with the release notes:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

6. Add a second owner to each crate, so the crates do not depend on one account. Each folder in `crates` has the name of its crate:

   ```sh
   for crate in $(ls crates); do
     cargo owner --add <github-user> "$crate"
   done
   ```

   The new owner must accept the invitation on crates.io. You can also add a GitHub team, as `github:spatie:<team>`. A team owner can publish and yank, but cannot add or remove owners.
7. Delete the API token on crates.io, and run `cargo logout`.

## Part 2: later releases

### 1. Choose the version

Before 1.0, Cargo treats the middle number as the major version:

- If the release breaks the public API of any crate, raise the middle number: 0.1.3 becomes 0.2.0.
- In other cases, raise the last number: 0.1.3 becomes 0.1.4.

The tool `cargo-semver-checks` finds API changes that break code of users.

### 2. Raise the version in a pull request

1. Create a branch from `main`, for example `release-0.2.0`.
2. In the root `Cargo.toml`, change the version in `[workspace.package]`. Also change the `version` of the 14 `flareapp` crates in `[workspace.dependencies]`. Search the file for the old version to find all 15 lines.
3. Run `cargo check --workspace`. Cargo then writes the new versions to `Cargo.lock`.
4. If the middle number changed, change the version in the installation example in `README.md`.
5. Commit `Cargo.toml`, `Cargo.lock` and `README.md`. Open a pull request, and merge the pull request when CI passes.

### 3. Publish

Run these commands in the root of the repository:

```sh
git switch main
git pull
cargo publish --workspace --exclude '*-playground' --dry-run
cargo publish --workspace --exclude '*-playground'
```

Then do steps 1, 2 and 5 of "After the publish" in Part 1, with the new version.

### A new crate in the workspace

The first version of a new crate needs a manual publish with a token that has the scope `publish-new`. Add the crate to the publish order in this guide, and to trusted publishing in Part 3.

## Part 3: publish from GitHub Actions

Trusted publishing lets a GitHub Actions workflow publish without a token in the repository secrets. The workflow asks crates.io for a token that is valid for a short time. crates.io supports trusted publishing only for crates that already exist, so do Part 1 first.

1. On crates.io, open the settings of each crate. Add a trusted publisher for GitHub with the owner `spatie`, the repository `flare-client-rust` and the workflow `release.yml`.
2. Add `.github/workflows/release.yml`:

   ```yaml
   name: Release

   on:
     push:
       tags: ['v*']

   jobs:
     publish:
       runs-on: ubuntu-latest
       permissions:
         contents: read
         id-token: write
       steps:
         - uses: actions/checkout@v7
         - uses: dtolnay/rust-toolchain@stable
         - uses: rust-lang/crates-io-auth-action@v1
           id: auth
         - run: cargo publish --workspace --exclude '*-playground' --locked
           env:
             CARGO_REGISTRY_TOKEN: ${{ steps.auth.outputs.token }}
   ```

3. From then on, step 3 of Part 2 becomes: push the tag `v<version>` on the merged commit of the release pull request.

## If something goes wrong

- If a publish stops in the middle, the crates before the failure stay published. Fix the cause. Then publish the remaining crates with `cargo publish -p`, in the publish order.
- If a release has a bug, publish a new version with the fix. To stop new projects from using the bad version, run `cargo yank --version <version> <crate>`. Existing `Cargo.lock` files keep the version. `cargo yank --undo` reverses a yank.
- If you published a crate with a wrong name, you can delete the crate in its settings on crates.io in the first 72 hours.
