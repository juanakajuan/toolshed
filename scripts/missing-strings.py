#!/usr/bin/env python3
"""Lists the texts of the app that have no Spanish translation yet.

Usage: scripts/missing-strings.py [--json | --guess]. --guess also lists sentences in the code
that may be shown some other way. Exits with 1 when something is missing."""
import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
STRING = re.compile(r'"((?:[^"\\]|\\.)*)"')
# Which strings of a call are shown: all of them, or those left after the first argument.
ALL, REST = "all", "rest"
CALLS = {
    "heading": ALL, "small": ALL, "pill": ALL, "toast": ALL, "tr": ALL, "trf": ALL, "figure": ALL, "section": ALL, "unseen": ALL,
    "button": REST, "Editor::new": REST, "OptionsPanel::new": ALL, "segments": REST, "toggle": REST, "empty_state": ALL, "header": ALL, "tool": "tool",
    "Opt::seg": REST, "Opt::menu": REST, "Opt::toggle": REST, "Opt::file": "label", "Opt::text": "text",
}
FIELDS = re.compile(r'\b(?:title|subtitle|note|verb|noun|input|ask|intro|hint|empty|about):\s*(?:Some\()?"((?:[^"\\]|\\.)*)"')


# Option keys and icon names that look like texts.
NOT_SHOWN = set("""target delay pointer hide format lang copy lines scroll-text black space case fold min hidden search circle-check type ssid password level dark
light size channels system microphone limit name text-cursor-input circle-alert folder-open hard-drive wifi mains display kernel.org file tool for place page
link group byte item word""".split()) | {"input device", "#FFFFFF"}


def clean(source):
    """Drops tests and comments, leaving strings alone."""
    source = source.split("#[cfg(test)]\nmod tests")[0]
    return re.sub(r'("(?:[^"\\]|\\.)*")|//[^\n]*', lambda m: m[1] or "", source)


def unescape(text):
    text = re.sub(r"\\\n\s*", "", text)
    text = re.sub(r"\\u\{([0-9a-f]+)\}", lambda m: chr(int(m[1], 16)), text)
    return re.sub(r"\\(.)", lambda m: {"n": "\n", "t": "\t", "r": "\r", "0": "\0"}.get(m[1], m[1]), text)


def arguments(source, start):
    """The arguments of a call whose bracket opens just before `start`."""
    depth, at, parts, first = 0, start, [], start
    while at < len(source):
        c = source[at]
        if c == '"':
            at = STRING.match(source, at).end()
            continue
        if c in "([{":
            depth += 1
        elif c in ")]}":
            if depth == 0:
                return parts + [source[first:at]]
            depth -= 1
        elif c == "," and depth == 0:
            parts.append(source[first:at])
            first = at + 1
        at += 1
    return parts


def strings(text, consts):
    text = re.sub(r'format!\((?:[^()"]|"(?:[^"\\]|\\.)*"|\([^()]*\))*\)', "", text)
    # What is compared with is not shown.
    text = re.sub(r'(?:[=!]=|get\(|icon\(|contains\()\s*"(?:[^"\\]|\\.)*"', "", text)
    found = STRING.findall(text)
    for name in re.findall(r"\b[A-Z][A-Z_]{2,}\b", re.sub(STRING, "", text)):
        found += STRING.findall(consts.get(name, ""))
    return found


def used():
    found = {}
    everything = {path: clean(path.read_text()) for path in sorted((ROOT / "src").rglob("*.rs"))}
    for path, source in everything.items():
        consts = dict(re.findall(r"\b(?:const|static) ([A-Z_]+):[^=;]*?=\s*(&?\[.*?\]);", source.replace("; ", ";"), re.S))
        texts = list(FIELDS.findall(source))
        for call, which in CALLS.items():
            for match in re.finditer(r"(?<![\w.:])" + re.escape(call) + r"\(", source):
                if source[: match.start()].endswith("fn "):
                    continue
                args = arguments(source, match.end())
                if which == "tool":
                    texts += [text for arg in args[1:3] + args[7:8] for text in STRING.findall(arg)] if len(args) >= 8 else []
                elif which == "label":
                    texts += STRING.findall(args[1])
                elif which == "text":
                    texts += [text for arg in args[1:2] + args[3:4] for text in STRING.findall(arg)]
                else:
                    texts += [text for arg in args[which == REST :] for text in strings(arg, consts)]
        texts += [f"# {noun}" for noun in re.findall(r'format::count\((?:[^()"]|\([^()]*\))*"([a-z ]+)"', source)]
        if path.name == "catalog.rs":
            texts += re.findall(r'Self::\w+ => "([^"]+)"', source)
        for text in texts:
            text = unescape(text)
            # Numbers, sizes and names of formats read the same everywhere.
            if text not in NOT_SHOWN and re.search(r"[^\W\d_]{2,}", text) and not re.fullmatch(r"[\W\d_]*(?:[A-Z\d]{2,5}|px|dpi|kbps|fps|Hz|kHz|MB|KB|GB)[\W\d_]*", text):
                found.setdefault(text, str(path.relative_to(ROOT)))
    return found


def guesses():
    """Capitalized strings outside of format!, commands and comparisons. Some are never shown."""
    drop = re.compile(r'(?:format!|expect|context|bail!|anyhow!|eprintln!|get|args?|toast_error|env|starts_with|strip_prefix|contains|[=!]=)\(?\s*(?:\|\| )?"(?:[^"\\]|\\.)*"')
    for folder in ("src/ui", "src/tools/system"):
        for path in sorted((ROOT / folder).rglob("*.rs")):
            for text in map(unescape, STRING.findall(drop.sub("", clean(path.read_text())))):
                if re.match(r"[A-Z][a-z]*(?:[ …?.’,]|$)", text) and re.search("[a-z]{2}", text) and "{" not in text:
                    yield text, str(path.relative_to(ROOT))


table = json.loads((ROOT / "assets/i18n/es.json").read_text())
texts = used()
if "--guess" in sys.argv:
    texts = dict(guesses()) | texts
missing = {text: where for text, where in texts.items() if text not in table}
if "--json" in sys.argv:
    print(json.dumps(missing, ensure_ascii=False, indent=0))
else:
    for text, where in missing.items():
        print(f"{where}: {text}")
    print(f"{len(texts)} texts, {len(missing)} missing", file=sys.stderr)
sys.exit(bool(missing))
