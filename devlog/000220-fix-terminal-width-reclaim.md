# 000220 - Reclaim a wider PTY

## Agent
- Grok 4.7 @ triage branch fix/terminal-width-reclaim

## Intent
Stop a session staying wider than this device until the header Refit button
is pressed.

## Decisions
- 2027-01-01T09:06-0800 Decision: When this client is in front and the selected
  session's host size drifts from the size this screen fitted, reclaim
  immediately. The Refit button and the resume path already did this. A
  `TerminalSync` or `Snapshot` that arrived while the client was already in
  front only recorded the wider size, so the grid kept the other width until
  the button was pressed.
- 2027-01-01T09:06-0800 Decision: Do not reclaim while backgrounded. A blurred
  client still waits until it is in front, so it does not fight the device
  the user is actually looking at.

## What Changed
- 2027-01-01T09:06-0800 `flutter/triage_client/lib/main.dart`: Foreground selected session reclaims a drifted host size when a sync frame or snapshot reports it.
- 2027-01-01T09:06-0800 `flutter/triage_client/test/widget_test.dart`: A wider snapshot while in front resizes back to this device. The re-select tests no longer expect that reclaim to wait for a session switch.

## Commits
- HEAD: fix(client): reclaim a PTY that is wider than this screen
