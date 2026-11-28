# TS Remote 0.2.7 — local verification, 2026-11-29

This run continues the unfinished 0.2.7 work. All executed desktop/network
checks use this Windows machine, isolated instances and isolated data. They
do not certify two physical computers or physical multi-monitor operation.

## Automated checks

`installer/scripts/build.ps1 -Zip` runs format, clippy, workspace tests and
the x64 release build before publishing a verified staging package.

* Format: PASS.
* Clippy, workspace and all targets, warnings denied: PASS.
* Workspace tests: **498 passed, 0 failed, 5 ignored** across 45 result groups.
  The five ignored cases require an active real Tailscale installation.
* `installer/tests/uninstall-safety.ps1`: PASS, read-only checks only.
* Release, package verification and release UI checks: IN_PROGRESS.

New regressions cover remembered pairing-data selection, minimum-background
compatibility (window 0.2.8 / minimum 0.2.7 / background 0.2.7 is reusable),
unknown-version preservation, per-window sound subscriptions, stale
microphone-route generations, input overflow, ownership recovery fencing,
same-session reopen with stale input in both queues, and sender cancellation
when an input barrier times out.

The first lint pass found a collapsible conditional and a test-module
placement issue. Both were corrected before the successful full check; no
test was disabled or weakened. The complete build log is retained locally
at `.codex/package-build-0.2.7.log`.

## Codec benchmark

Command: `cargo run -p tsremote-codec --example pipeline_bench --release --locked -- 3838 1858 1920 60 180`.

Source 3838×1858, encoded 1920×928, requested 60 fps, 6 warmup frames,
180 measured frames, all 180 decoded. Microsoft software H.264 encoder and
decoder were selected. CPU time 3.1094 s, wall time 3.6016 s, throughput
49.98 fps on 4 logical CPUs. This excludes transport, capture and GUI
rendering; it is not a promise of whole-program CPU usage or 60 fps on a
remote link. Raw benchmark output is retained in `.codex/resume-perf-0.2.7.log`.

## Remaining acceptance

Real two-computer direct/DERP tests, actual installed-service upgrade/reuse,
UAC and secure-desktop control, controller cross-monitor following, host
multi-monitor control, different GPUs/hardware codecs, microphone recording
through a virtual audio cable, actual uninstall/data removal and abnormal
device/driver recovery remain pending. No administrator/system configuration
changes were made for this run.
