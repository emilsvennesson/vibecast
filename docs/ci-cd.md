# CI and releases

The [CI workflow](../.github/workflows/ci.yml) validates pull requests and
pushes to main. The [release workflow](../.github/workflows/release.yml)
manages two independent drafts in the same repository. Both call the
[Cast consumer workflow](../.github/workflows/cast.yml). The weekly
[audit](../.github/workflows/audit.yml) continues to check Cargo advisories and bans.
Keep actions pinned to commit SHAs.

## Pull requests

GitHub uses the PR title as the squash commit subject. CI checks the title
when you open, edit, update or reopen a PR. Use `type(scope): description`,
for example `fix(android): retry certificate setup`. The scope names the
crate or area. You can fix a failed title check by editing the PR title.

Keep **ci-success** as the only required check. It fails on errors,
cancellations and skipped jobs whose filter matched.

| Change | Checks |
| --- | --- |
| App or shared Rust code and Cargo files | Formatting, Clippy, nextest and doctests on Linux and macOS, Rust 1.91 build, cargo-deny, Android build and lint |
| Cast library, example, Python, packaging or release configuration | External Rust builds with and without media, clean Python wheel installs on Linux x86_64 and Apple Silicon, loopback sender tests |
| README, docs, Cast or workflow changes | Relative links, example snippets, package versions, release routing and wheel inventory |
| Docker recipes | Local image build without pushing |

Python-only edits skip Android. A shared Rust change runs both suites.
The consumer job checks that the receiver can compile without media or
vibecast and that the Android facade excludes the Rust mDNS responder.
The test sender connects over TLS with ephemeral test certificates. Real
device authentication, discovery on a LAN and streaming provider accounts
require separate device checks.

## Independent releases

| Product | Tag | Changelog | Outputs |
| --- | --- | --- | --- |
| vibecast | `vX.Y.Z` | [App history](../CHANGELOG.md) | Linux and macOS binaries, APK, GHCR images and Homebrew |
| Cast | `cast-vX.Y.Z` | [Library history](../cast/CHANGELOG.md) | Tagged Rust source and matching Linux x86_64 and macOS arm64 Python wheels |

release-please opens separate PRs from Conventional Commits. The root
component tracks product changes. Its exclusions cover Python bindings,
the Python facade, examples and consumer tests. The Cast component
tracks `cast/`. A shared receiver fix therefore qualifies for both PRs.
Changes confined to the root dependency files trigger consumer CI but
need a corresponding change under `cast/` to enter the library history.

The app version drives workspace members that inherit it and Android
`versionName`. Cast packages declare their own synchronized versions.
The wheel takes its version from `cast-receiver-ffi`. The release job
refreshes both Cargo lockfiles on each open release PR. After merging
one, refresh the other against main and review both lockfiles before merging.
The app consumes local library sources and attaches its source revision,
so the app can ship before the next Cast tag.

Use `fix(scope): ...` for fixes, `feat(scope): ...` for additions and
`!` for breaking changes. On 0.x, fixes and features bump the patch
and breaking changes bump the minor. Include migration instructions for
incompatible Rust or Python APIs. Review the relevant changelog in each PR.

## Promotion and recovery

Merging a release PR creates a draft and a tag. Tags are visible before
promotion. A Cast build tests the tagged checkout and installs each wheel
outside the source tree. Publication requires both tested platforms,
matching metadata, SHA-256 checksums and provenance. Cast releases leave
GitHub Latest, Docker and Homebrew untouched. No job publishes to PyPI or crates.io.

The app job builds its own assets. Version and SHA container tags can
already exist when another build fails. The moving image tags and GitHub
Latest are updated only after all app builds succeed. Homebrew follows
publication. These operations are sequential and can fail independently.

1. For a transient failure, inspect the tag, source SHA and draft. Rerun
   the failed jobs in the original run so the release outputs and successful
   artifacts still refer to the same commit.
2. If a wheel or signed APK is missing, keep that draft private. Verify
   the rebuilt artifact before retrying promotion. A partial upload can
   be overwritten only while the release is a draft.
3. If the image aliases already moved, confirm the image digest before
   resuming. If only Homebrew failed, rerun just that job using the
   published checksums. Never delete or retarget published tags.
4. If the source needs fixing, land a new commit and cut a new version.
   Keep the failed tag as the release history boundary. Check the pending
   PR for the other product independently.

## Local consumer rehearsal

Run in a fresh Python 3.11+ virtual environment. The build needs Rust,
a C toolchain, CMake and OpenSSL. The test generates its own TLS material.

```sh
python -m pip install wheel==0.48.0
python cast/tests/check.py
python cast/python/build.py
python -m pip install target/wheels/*.whl
python -m pip install grpcio-tools==1.86.1
bash cast/tests/run.sh
```

## Required secrets & configuration

Repo settings:
- Repository is **public** (required for unauthenticated `brew`/asset/image
  pulls and free arm64 runners).
- Actions → Workflow permissions → **Allow GitHub Actions to create and approve
  pull requests** (so release-please can open its PR).
- Branch protection on `main`: require the **`ci-success`** check.
- A **public** tap repo `emilsvennesson/homebrew-vibecast` with a `Formula/`
  directory.

Secrets (Settings → Secrets and variables → Actions):

| Secret | Used by | Notes |
| --- | --- | --- |
| `ANDROID_KEYSTORE_BASE64` | build-android | base64 of the release keystore (`.jks`) |
| `ANDROID_KEYSTORE_PASSWORD` | build-android | keystore password |
| `ANDROID_KEY_ALIAS` | build-android | signing key alias |
| `ANDROID_KEY_PASSWORD` | build-android | key password |
| `HOMEBREW_TAP_DEPLOY_KEY` | homebrew | private ed25519 deploy key with write to the tap repo |
| `GITHUB_TOKEN` | most jobs | automatic; GHCR push, release upload, release-please |

### Branch protection + the release PR

The release PR is opened by `github-actions[bot]` with the automatic
`GITHUB_TOKEN` — no PAT secret is needed. GitHub's anti-recursion rules still
apply, with one carve-out: `pull_request` events (`opened`, `synchronize`,
`reopened`) from `GITHUB_TOKEN`-created PRs **do** create CI runs, but in an
*approval-required* state. Approve them once via the "Approve workflows to
run" banner in the PR merge box and the `ci-success` check passes like any
other PR. If branch protection requires the check and the runs are never
approved, the release PR stays blocked (admin-merge also works).

The Android keystore is stable across releases — losing it blocks future signed
upgrades. Keep the `.jks` + passwords somewhere safe.

## Running the equivalent checks locally

| Check | Command |
| --- | --- |
| Format | `cargo fmt --all --check` |
| Lint | `cargo clippy --all-targets --all-features -- -D warnings` |
| Tests | `cargo nextest run --all-features --profile ci` |
| Doctests | `cargo test --doc --all-features` |
| MSRV | `cargo +1.91 build --all-targets --all-features --locked` |
| Supply chain | `cargo deny check` |
| Android | `cd android && ./gradlew :app:assembleDebug lintDebug ktlintCheck detekt` |
| Fix Kotlin style | `cd android && ./gradlew ktlintFormat` |
| Docker (from source) | `docker build -t vibecast .` |
| Lint workflows | `actionlint` |
| Release dry-run | `npx release-please@17 release-pr --dry-run --repo-url=emilsvennesson/vibecast --token=$(gh auth token) --config-file=release-please-config.json --manifest-file=.release-please-manifest.json` |

## Running the container

```sh
# mDNS discovery needs host networking; mount a data dir for config + certs.
docker run --rm --network host \
  -v "$HOME/.vibecast:/data" \
  ghcr.io/emilsvennesson/vibecast:latest --data-dir /data
```
