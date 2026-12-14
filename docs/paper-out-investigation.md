# Paper-out recovery investigation

Automatic retry of a post after paper runs out is conditional on a physical PD01 trial. A partial strip followed by one complete copy is acceptable, but retry must never follow an arbitrary uncertain transfer.

## Current behaviour

The receiver sends an `A3` state request before and after each print. Its reply parser currently recognises only `AE` flow-control notifications (`10` paused, `00` ready). It does not interpret an `A3` reply as a paper-out signal. After the server authorises a print attempt, a disconnect, timeout or incomplete printer feedback becomes **uncertain**. The server holds that delivery rather than retrying it. A successful Bluetooth transfer is evidence that bytes reached the printer, not that paper emerged.

## Physical trial

Use a dedicated test account and printer. Save the receiver serial log, printer notifications and server delivery state for each run. Do not test with a real friend's post.

1. Print a complete baseline post with paper fitted. Record the `A3` and `AE` notifications before, during and after transfer.
2. Remove paper before another post starts. Record whether the printer reports paper-out before the receiver sends any raster bytes.
3. Start with enough paper for part of a post, then run out during transfer. Record whether paper-out has a distinct, stable status response, when it arrives, and whether the printer reports ready without paper.
4. Refit paper without restarting the receiver. Record any status transition and whether a fresh complete print succeeds.
5. Repeat the paper-out cases after a receiver power loss and a server restart, checking that the original seven-day expiry and one-delivery identity survive.

The trial must distinguish a paper-out signal from low battery, a closed lid, ordinary flow control and a lost Bluetooth connection. Capture raw notification bytes before implementing a parser; a command sent by the receiver is not evidence of the reply's meaning.

## Decision gate

Implement automatic retry only if the trial shows a reliable, timely paper-out signal. Then classify that specific signal as a definite failed attempt, preserve the original queued post and expiry, and allow a complete retry only when the printer reports ready and the normal print rules permit it. Keep other post-authorisation errors uncertain. If the signal cannot be distinguished reliably, retain the current hold-for-inspection behaviour.
