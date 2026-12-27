# 000215 - Bump Version to 0.4.0

## Agent
- Antigravity @ triage branch chore/bump-version-0-4-0

## Intent
Bump the workspace, crate, and Flutter client release version from `0.3.0` to `0.4.0` after merging the 33-PR feature stack (`#212` through `#246`) so a new release can be published.

## Decisions
- 2026-12-27T08:50-0800 Decision: Bump minor version `0.3.0` to `0.4.0` using `scripts/bump-version.sh 0.4.0` rather than hand-editing version fields, keeping `VERSION`, `Cargo.toml`, `Cargo.lock`, and `flutter/triage_client/pubspec.yaml` synchronized.

## Progress
- [x] Create worktree `worktrees/bump-version-0-4-0` off `origin/main`
- [x] Initialize branch plan and devlog
- [x] Run `scripts/bump-version.sh 0.4.0` and verify `--check` plus `cargo check --workspace --locked`
- [x] Commit, push, and open release bump PR

## What Changed
- 2026-12-27T08:50-0800 `VERSION`, `Cargo.toml`, `Cargo.lock`, `flutter/triage_client/pubspec.yaml`, `devlog/000215-chore-bump-version-0-4-0.md`, `devlog/plans/000215-01-bump-version-0-4-0.md`: Propagated `0.4.0` via `scripts/bump-version.sh 0.4.0` and verified `scripts/bump-version.sh --check` plus `TRIAGE_SKIP_FLUTTER_BUILD=1 cargo check --workspace --locked`.

## Commits
- HEAD: chore(release): bump version to 0.4.0
