## Thinking

The approval chip headline is `pending_approval_reason`. When the on-device
judge fails to load, that field is the latched string "local model failed to
load", so the chip bar shows the failure instead of the question on the
terminal. The buttons are still parsed from the screen, and a numbered choice
sends only its digit.

The Expressive theme does not style this strip. `ApprovalChipsBar` paints its
own containers and does not use `TextButton` or `IconButton`, which are the
widgets opted into `StyleVariant.material3Expressive`.

The office speech bubble uses the same reason and would read
"Approve: local model failed to load".

## Plan

1. Treat judge status strings as not a prompt: `local model ...`,
   `judge queue is full`, and the disabled/off judging messages.
2. When the daemon reason is one of those, use the detected terminal line.
3. Skip the same strings in the office approval bubble so it falls back to
   the tool name.
4. Cover both with tests.
