## Thinking

The header Refit button measures this screen and puts the shared PTY back to
that grid. Until it is pressed, a `TerminalSync` or `Snapshot` from a wider
host is applied and left there. The grid is already the right width, so no
new layout fires, and the too-wide column count stays. Lines wrap past the
right edge.

Reclaim on resume already exists. The missing case is drift that arrives
while this client is already in front.

## Plan

1. After a sync frame or snapshot records a host size for the selected
   session, reclaim when this client is in front and the sizes differ.
2. Leave the backgrounded path alone.
3. Cover a wider snapshot while in front, and update the tests that expected
   the reclaim to wait for a re-select.
