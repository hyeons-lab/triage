# Devlog: Switch CI Code Review to Gemini 4 Hydrogen

- **Agent:** Antigravity @ triage branch ci/gemini-4-hydrogen-review
- **Intent:** Switch the automated GitHub Actions PR code review workflow from `gemini-4-carbon` to `gemini-4-hydrogen`.

## What Changed

- 2026-12-11T23:12-0800 `.github/workflows/code-review.yml`: Define job-level `GEMINI_REVIEW_MODEL: 'gemini-4-hydrogen'` and pass it to both `run-gemini-cli` (`gemini_model`) and `Post Review Comment` (`GEMINI_MODEL`).
- 2026-12-11T23:17-0800 `scripts/format_review_comment.py`: Default `build_comment_body` to `Gemini 4 Hydrogen` and derive the display label from `GEMINI_MODEL` via `format_model_label` so `.github/workflows/code-review.yml` acts as the single source of truth.

## Decisions

- 2026-12-11T23:12-0800 Update `.github/workflows/code-review.yml` and `scripts/format_review_comment.py` together, and pass `GEMINI_MODEL` from `code-review.yml` into `Post Review Comment` so future model upgrades only touch one line in the workflow.
- 2026-12-11T23:17-0800 Reserve `000181` through `000196` and use `000197` for this branch devlog/plan so rebases never collide with the in-flight `devlog/000181-*` through `devlog/000196-*` PRs (`#229` and `#212`..`#218`).

## Commits

- `HEAD`: ci: switch code review workflow to gemini-4-hydrogen

## Progress

- [x] Update `.github/workflows/code-review.yml` and `scripts/format_review_comment.py` to `gemini-4-hydrogen` / `Gemini 4 Hydrogen`
- [x] Validate workflow YAML and formatter script
- [x] Commit, push, and open PR
- [x] Verify CI and PR Code Review pass with `gemini-4-hydrogen`
