---
name: verify
description: Verify Toolshed on Linux through its GPUI desktop window and command line. Use after changes to navigation, launcher handoff, text tools or CLI behavior.
---

# Verify Toolshed

## Launch

From the checkout root, use the pinned Rust toolchain and Cargo.lock. Desktop runs need Xvfb with `xvfb-run -d` (auto-display), xauth, dbus-run-session, xdotool, ImageMagick 7, jq and Vulkan. On a headless host install Mesa lavapipe and point `VK_DRIVER_FILES` at its `lvp_icd.json` if hardware presentation fails.

```bash
cargo build --release --locked
drive=.agents/skills/verify/drive
"$drive" doctor
```

Each desktop invocation starts the release binary with no arguments on its own X server and session bus. A fresh home and runtime directory isolate settings, clipboard and single-instance requests. No account, seed database or port required. Never send a second launch to the normal desktop. The CLI recipe needs only the build and standard shell utilities.

## Doctor

Run `"$drive" doctor` first when troubleshooting. It reads the catalog, checks the running executable and display socket, and captures the mapped Toolshed window until the frame has more than 256 colors. Inspect `home.png` for the home grid and Search tools field before accepting readiness. Check `app.log` and `actions.log` on failure. A black frame can indicate missing Vulkan presentation support.

## Drive

Read the [feature map](features/README.md). Run each listed entry point separately. The helper repeats the startup checks, focuses windows by title and sends real keys or a second command. GPUI draws its controls itself. Inspect screenshots alongside the command trace. The stdio MCP server, Dolphin integration, desktop shortcuts and native Wayland behavior require separate proof.

## Evidence

Each invocation prints a unique directory under `/tmp/toolshed-<case>.*`. Record its path and feature ID. Keep the build checksum, action trace, exit code and before/after frames or CLI input/output. Check the visible result and independent side effects such as recent history and original file contents. Exit zero alone cannot prove the rendered counts or search results.

Use public actions. Avoid internal setters and test endpoints. Mock only at existing external boundaries. For dry runs inspect file changes, network activity and launched programs before claiming no side effects. A disposable profile cannot isolate system services or arbitrary files. Avoid destructive tools on the host.

## Cleanup

The helper stops its own app PID, exits the private bus and X server, and removes its temporary home on success or failure. Never kill by name. Confirm `exit-code` and the expected artifacts still exist after return. Copy evidence out of /tmp for long-term retention.

## Helpers

Run `"$drive" ctrl-k`, `"$drive" ctrl-f`, `"$drive" quick`, `"$drive" words` or `"$drive" json`. Each command starts from scratch and finishes without a persistent session.
