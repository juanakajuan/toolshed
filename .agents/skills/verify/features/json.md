# JSON Formatter on standard input

Turn an object into compact JSON with sorted keys.

## Sub-features

- `json-minify` removes formatting whitespace.
- `json-sort` orders object keys alphabetically.

## How to get to it (user POV)

Pipe `{ "b": 2, "a": 1 }` into `toolshed run json --indent=Minify --sort`.

## Driving it with drive

Preconditions: release build available. No display needed.

- Run `"$drive" json`. Inspect `input.json` and the flags in `actions.log`.
- Require exit code 0 and `output.json` containing exactly `{"a":1,"b":2}` followed by a newline.

## Gotchas

Omitting the sort switch preserves input key order. Keep the fixture deliberately out of order.
