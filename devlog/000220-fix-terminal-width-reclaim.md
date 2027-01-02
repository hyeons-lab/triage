# 000220 - Reclaim a wider PTY

## Agent
- Grok 4.7 @ triage branch fix/terminal-width-reclaim

## Intent
Stop a session staying wider than this device until the header Refit button
is pressed.

## Decisions
- 2027-01-01T22:47-0800 Decision: Foreground reclaim of a wider host runs on the next frame, and that frame is scheduled explicitly. A sync does not draw a frame by itself, so a post-frame measurement registered from the socket waited until the next tap, which is why only the Refit button cleared a torn layout on an idle Android screen. The callback uses the same forced redraw as the button, after layout, and still refuses to jiggle the host width when the screen could not be measured.
- 2027-01-01T22:01-0800 Decision: Foreground reclaim of a wider host ends with the same one-row redraw as the header Refit button. A single width SIGWINCH leaves full-screen apps showing a torn grid on Android; shrinking one row and restoring it is what makes the shell repaint. The jiggle uses this device's fit, never the host size.
- 2027-01-01T21:26-0800 Decision: Foreground reclaim compares columns only.
  Width is a total order, so two resumed peers cannot each answer the
  other's broadcast. A check on either axis loops when one grid is wider
  and shorter and the other is narrower and taller. A shorter host wraps
  inside this screen and is left alone. If refit does not move a view that
  already equals the host size, resize to this device's fit and skip the
  one-row jiggle, so an unmounted pane does not SIGWINCH the other grid.
- 2027-01-01T21:20-0800 Decision: The reflowed-fetch test counts three
  `fetchTerminalRows` calls. A wider sync both invalidates the in-flight
  page and reclaims this device's fit, and that second reflow schedules
  one more fetch. The old expectation of two described the path before
  foreground reclaim.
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
- 2027-01-01T22:47-0800 `flutter/triage_client/lib/main.dart`: A wider host schedules a frame and, after layout, runs the header Refit path. The live grid counts as this device's width too, so a sync that stored the host width as the fit still reclaims.
- 2027-01-01T22:01-0800 `flutter/triage_client/lib/main.dart`: After a wider host is replaced with this device's fit, reclaim sends the one-row redraw the Refit button uses, so Android full-screen apps repaint instead of keeping torn cells.
- 2027-01-01T21:26-0800 `flutter/triage_client/lib/main.dart`: Foreground reclaim runs only when the host has more columns than this device fitted. An unmoved view that already equals the host size is resized to this device's fit without the row jiggle.
- 2027-01-01T21:20-0800 `flutter/triage_client/test/widget_test.dart`: The mid-flight reflow test expects three history fetches, including the one foreground reclaim adds when the sync is wider than this screen. A wider-but-shorter host is reclaimed. A taller-but-narrower host is not.
- 2027-01-01T09:06-0800 `flutter/triage_client/lib/main.dart`: Foreground selected session reclaims a drifted host size when a sync frame or snapshot reports it.
- 2027-01-01T09:06-0800 `flutter/triage_client/test/widget_test.dart`: A wider snapshot while in front resizes back to this device. The re-select tests no longer expect that reclaim to wait for a session switch.

## Commits
- 34837aa: fix(client): reclaim a PTY that is wider than this screen
- 67f754e: fix(client): reclaim only when the host is wider
- HEAD: fix(client): redraw a wider PTY after the screen lays out
