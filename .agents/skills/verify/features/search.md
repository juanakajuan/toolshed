# Main window keyboard search

Find a tool by name without browsing categories.

## Sub-features

- `search-focus` moves keyboard input to Search tools.
- `search-open` opens the highlighted match and records it in Recent.

## How to get to it (user POV)

From Home press Ctrl+K or Ctrl+F, type `word counter` and press Enter.

## Driving it with drive

Preconditions: doctor shows the home grid.

- Ctrl+K — run `"$drive" ctrl-k`.
- Ctrl+F — run `"$drive" ctrl-f`.

For each, check `results.png` for the query and highlighted Word Counter. In `opened.png` expect the dropdown closed and an empty Word Counter showing zero words. Confirm `state.json` starts its recent list with `word-counter`.

## Gotchas

The search field and Quick Launcher look similar. The main window must remain visible with its search dropdown.
