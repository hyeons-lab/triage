# 000219 - Approval chip reason

## Agent
- Grok 4.7 @ triage branch fix/approval-chip-reason

## Intent
Stop showing "local model failed to load" as the approval chip headline.
Show the question that is on the terminal.

## Decisions
- 2026-12-30T23:09-0800 Decision: Keep the failure in the judge audit log. Only the
  surfaces that speak to a person skip it. The chips still appear, and a
  numbered choice still sends its digit, because that is the key the prompt
  is waiting for.
- 2026-12-30T23:09-0800 Decision: Do not restyle the chips for Material 3
  Expressive. They are not Material buttons. The Expressive opt-in lives on
  `chore/material-ui` and does not change this strip.
- 2026-12-30T23:09-0800 Devlog number is 000219. 000216 through 000218 belong to
  the Flutter, office, and material_ui branches.

## What Changed
- 2026-12-30T23:09-0800 `flutter/triage_client/lib/terminal/approval_prompt_parser.dart`: Internal judge status is not used as the chip headline. The on-screen question is.
- 2026-12-30T23:09-0800 `flutter/triage_client/lib/models/virtual_office_scene.dart`: The same status no longer becomes the office approval bubble.
- 2026-12-30T23:09-0800 `flutter/triage_client/test/approval_prompt_parser_test.dart`, `flutter/triage_client/test/virtual_office_scene_test.dart`: Cover the failed-model reason.

## Commits
- HEAD: fix(client): hide judge load failures from approval chips
