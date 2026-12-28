# Word Counter file opening

Read a text file and inspect its length and repeated words.

## Sub-features

- `words-file` opens the supplied file unchanged.
- `words-count` groups repeated words regardless of case.

## How to get to it (user POV)

Run `toolshed word-counter words.txt` with a plain text file.

## Driving it with drive

Preconditions: doctor passes. The driver creates `Pear pear plum.` without a trailing newline.

- Run `"$drive" words`. Check the invocation and byte comparison in `actions.log` and the preserved `words.txt`.
- Inspect `opened.png` for that text, 3 words, 15 characters, 2 unique words, 1 sentence and pear occurring twice. Check `state.json` for the recent tool.

## Gotchas

A trailing newline changes the character count. This is a window-only tool. The headless run command cannot verify it.
