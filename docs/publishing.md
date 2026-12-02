# Publishing the crates

This guide publishes the 17 crates of this workspace to crates.io. Part 1 is the first release, 0.1.0. Part 2 is every release after that. Part 3 explains the release workflow in GitHub Actions. Written 2026-11-24, for Cargo 1.90 and newer.

All crates share one version number, set in `[workspace.package]` in the root `Cargo.toml`. Each release publishes all crates, also the crates without changes. The playgrounds have `publish = false` and stay out of crates.io.

## The publish order

crates.io accepts a crate only when its dependencies are already on crates.io. `cargo publish --workspace` finds this order without help. You need the order only when you publish crates one by one. Crates on the same line do not depend on each other.

1. `flareapp-otlp`, `flareapp-macros`
2. `flareapp-core`
3. `flareapp-backtrace`, `flareapp-tracing`, `flareapp-log`, `flareapp-opentelemetry`
4. `flareapp-panic`, `flareapp-anyhow`, `flareapp-web`, `flareapp-sqlx`, `cargo-flareapp`
5. `flareapp-tower`, `flareapp-actix`, `flareapp-reqwest`, `flareapp-laravel`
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

The workspace uses patch-only releases. Check the latest published version of every crate before choosing the next patch version. For example, the release after 0.3.0 is 0.3.1. All 17 crates share the version, including crates without API changes.

This project policy also applies to breaking changes. Cargo normally treats a pre-1.0 minor release as a compatibility boundary, so describe any breaking changes explicitly in the release notes. The tool `cargo-semver-checks` can help identify them.

### 2. Raise the version in a pull request

1. Create a branch from `main`, for example `release-0.3.1`.
2. In the root `Cargo.toml`, change the version in `[workspace.package]` and all 16 internal requirements in `[workspace.dependencies]`. Each crate inherits the shared version.
3. Run `cargo check --workspace`. Cargo then writes the new versions to `Cargo.lock`.
4. Update any versioned installation examples. The README uses `cargo add flareapp`, so it does not need a version edit.
5. Commit the release changes. Open a pull request, and merge the pull request when its own CI passes.

### 3. Tag the release

Before the first tagged release, do the setup of Part 3 once.

Run these commands in the root of the repository. Use the new version in the tag:

```sh
git switch main
git pull
git tag v0.3.1
git push origin v0.3.1
```

The tag starts the `Release` workflow, which publishes the crates and creates the GitHub release. Part 3 explains the workflow.

When the workflow is done, do steps 1 and 2 of "After the publish" in Part 1, with the new version.

### A new crate in the workspace

The first version of a new crate needs a manual publish with a token that has the scope `publish-new`. Add the crate to the publish order in this guide, and to trusted publishing in Part 3.

## Part 3: the release workflow

The `Release` workflow in `.github/workflows/release.yml` runs when you push a tag that starts with `v`. The workflow does these steps:

1. Requires approval in the protected `release` environment. Checks that administrator bypass is disabled and that the environment allows only `v*` tags.
2. Makes sure that the tag is `v` plus the version in `Cargo.toml`, and that the tag is on a commit of `main`. Checks every crate against crates.io and accepts only the next stable patch version. Major, minor, prerelease and skipped patch versions stop the workflow. Crates already at their latest published version are skipped.
3. Runs `cargo publish --dry-run` for the remaining crates together, in dependency order.
4. Gets a crates.io token through trusted publishing.
5. Publishes the remaining crates to crates.io in dependency order. Cargo waits for dependencies to appear in the registry before publishing their dependents.
6. Creates the GitHub release. GitHub writes the release notes from the pull requests since the previous tag.

If a step fails, the workflow stops. The steps after the failed step do not run.

### Set up trusted publishing

Trusted publishing lets the workflow publish without a token in the repository secrets. The workflow asks crates.io for a token that is valid for a short time. crates.io supports trusted publishing only for crates that already exist.

Do this setup once, before the first tagged release. On crates.io, open the settings of each crate. Add a trusted publisher for GitHub with these values:

- Owner: `spatie`
- Repository: `flare-client-rust`
- Workflow: `release.yml`
- Environment: `release`

In the GitHub repository settings, create an environment named `release`. Add a required reviewer, disable administrator bypass, and select custom deployment branches and tags. Add exactly one rule: a **tag** rule named `v*`. Do not add a branch rule. The workflow checks these protections before requesting a publishing token, so a missing or unprotected environment stops publication.

The crates.io publisher must require the same environment. Remove any older publisher for this repository and workflow that leaves the environment empty, because an empty environment does not restrict the publisher to `release`.

crates.io trusts the workflow by its file name. If you rename `release.yml`, change the trusted publisher of each crate too.

## If something goes wrong

- If the workflow stops in the publish step, the crates before the failure stay published. Fix the cause, then rerun the workflow. The version check skips crates already at their latest published version and publishes only the remaining patch versions. If every crate is already published, the workflow stops without publishing anything. Create the GitHub release separately if needed.
- If a release has a bug, publish a new version with the fix. To stop new projects from using the bad version, run `cargo yank --version <version> <crate>`. Existing `Cargo.lock` files keep the version. `cargo yank --undo` reverses a yank.
- If you published a crate with a wrong name, you can delete the crate in its settings on crates.io in the first 72 hours.
