# Quick Launcher handoff

Open a tool from a compact search window while Toolshed is running.

## Sub-features

- `quick-show` brings up the launcher over the existing app.
- `quick-submit` dismisses it and opens the selected tool.

## How to get to it (user POV)

Run `toolshed --quick` while Home is open. Type `word counter` and press Enter.

## Driving it with drive

Preconditions: doctor passes and the instance socket exists.

- Run `"$drive" quick`. Check the second command in `actions.log` and the highlighted Word Counter in the compact launcher in `results.png`.
- Check `opened.png` for the full Word Counter and no launcher. Confirm `state.json` lists `word-counter` first in recent.

## Gotchas

Losing focus dismisses the launcher. Xvfb has no tray or global shortcut binding. This checks only the command entry point.
