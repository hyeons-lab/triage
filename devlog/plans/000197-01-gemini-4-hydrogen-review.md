# Plan: Switch CI Code Review Model to Gemini 4 Hydrogen

## Thinking

The GitHub Actions automated PR code review workflow (`.github/workflows/code-review.yml`) invokes `google-github-actions/run-gemini-cli@v0.1.22` with `gemini_model: 'gemini-4-carbon'`, and `scripts/format_review_comment.py` formats the posted PR comment banner with `"Antigravity Deep Reasoning Audit (Gemini 4 Carbon • {effort} effort)"` (updated together in commits `1c6f25a` and `263cd02`).

To switch the automated review workflow to Gemini 4 Hydrogen (`gemini-4-hydrogen`), both files need to be updated in lockstep so CI runs `gemini-4-hydrogen` and the posted PR comment header reports `Gemini 4 Hydrogen`.

## Plan

1. Update `.github/workflows/code-review.yml` line 81 from `gemini_model: 'gemini-4-carbon'` to `gemini_model: 'gemini-4-hydrogen'`.
2. Update `scripts/format_review_comment.py` line 216 from `Gemini 4 Carbon` to `Gemini 4 Hydrogen`.
3. Validate YAML syntax of `.github/workflows/code-review.yml` and Python compilation plus `build_comment_body` output of `scripts/format_review_comment.py`.
4. Update `devlog/000197-ci-gemini-4-hydrogen-review.md`, commit, push to `refs/heads/ci/gemini-4-hydrogen-review`, and open a PR.
5. Verify CI and the PR's own `Antigravity Code Review` run succeed using `gemini-4-hydrogen`.
