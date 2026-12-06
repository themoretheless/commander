# Hex close and pane focus — native qualification, 2026-10-31

Fresh CUA launch of the locally built native visual-qa application. The scenario injects egui input inside the actual application; this is not physical OS-key qualification.

HexSearch retains its former phase-144 acceptance conditions as an explicit checkpoint (UTF-16BE search, wrap, offset 110001, slot 10, width 16, query focus, unchanged bytes.bin pane cursor, no operation modal or copied fixture). Only then does it click Recent searches, require an open popup, press Escape, require popup closed with viewer still present, and press F10. Phase 153 capture requires no viewer or popup, no pending operation/modal/copied fixture, unchanged bytes.bin cursor and actual keyboard focus equal to the left pane's remembered row ID.

The fresh run captured successfully: 14/14 framebuffer/probe checks passed, all native effect counters zero. Inspected frame.png: viewer absent, bytes.bin row visibly focused, two-pane layout retained. The initial CUA AX observation returned cannotComplete after the short-lived application exited; fresh capture artifacts and source-bound readiness gates establish completion. Binary hash matches native-launch.json. Source hashes and command logs are retained here.

Remaining: physical OS Esc/F10 delivery, Escape closing the viewer itself in a native run, native busy-read/search close variants, VoiceOver. The previous source-only report remains historical. Broader 99-repository parity remains open.

Final checks: 2855 passed, 0 failed, 3 ignored; Clippy with warnings denied, default check, visual-qa build, formatting and diff whitespace checks passed.

## Native follow-up on 2026-12-05

The `hex_close_read` and `hex_close_search` fixtures open the production Hex viewer and keep a read or search pending until the window receives a key. macOS delivered Escape to the read fixture and F10 to the search fixture via CoreGraphics. Both runs captured the cancelled job, closed viewer, selected `bytes.bin` and restored keyboard focus on that row. Both runs passed all 14 capture probes with VoiceOver off and again with VoiceOver on. VoiceOver returned to its initial inactive state. The capture manifests and binary digest are indexed in the [native run record](2026-12-05-native.json).

The earlier composite `hex_search` run completed its popup and viewer close checks. The final build timed out at phase 75 of 159 after the Recent searches selection step, with offset 110001 and wrap enabled. Its later popup and close assertions remain unverified on this build.

To reproduce with physical keys, enable VoiceOver and run these commands one at a time. Focus the Commander window and press Escape in the first scenario or F10 in the second (Fn+F10 on a keyboard configured for media keys). Listen for the selected row after the viewer closes. The automatic captures verify application focus and cancellation. Physical key delivery and the spoken announcement require an operator observation.

```sh
cargo run --locked --features visual-qa -- --visual-qa hex_close_read --output target/hex-close-manual
cargo run --locked --features visual-qa -- --visual-qa hex_close_search --output target/hex-close-manual
```
