# Toolshed

54 small file, media, PDF, text and developer tools in one window, for Linux. Written in Rust with [GPUI](https://www.gpui.rs).

![Home page](docs/home.png)

A personal project. The layout is inspired by [Toolbox for Mac](https://mactoolbox.app). Toolshed is not affiliated with it and shares no code or assets with it.

## Run

```sh
cargo run --release                          # the home page
cargo run --release -- compress-video a.mov  # one tool, with files
cargo run --release -- --help                # every tool's name
./install.sh                                 # adds it to ~/.local/bin and the app menu
```

Results go to a new dated folder in Downloads for each run. Change the location in Settings. Originals are never changed, except by Batch Rename (which has Undo) and Find Duplicates (which uses the Trash).

## Programs it uses

A tool whose program is missing says so when you run it.

| Program | Used for |
| --- | --- |
| ffmpeg | Video and audio |
| ImageMagick | Images |
| Poppler, Ghostscript | PDFs |
| Tesseract and a language, such as `tesseract-data-eng` | Reading text in images |
| LibreOffice | Word, PowerPoint and Excel files |
| bsdtar (libarchive) | Archives |
| NetworkManager | Wi-Fi passwords |
| systemd, and kde-inhibit on KDE | Keep Awake |

## Add a tool

1. Write a `BatchSpec` (files in, files out) or `TextSpec` (text in, text out) in `src/tools/`. Its options are a table, and the screen is made from it.
2. Add a line to `TOOLS` in `src/catalog.rs`.

Tools that need their own screen go in `src/ui/screens/`.

What is not built yet is listed in [FEATURES.md](FEATURES.md).

## Credits

Fonts: Inter and JetBrains Mono (SIL Open Font License). Icons: Lucide (ISC). Passphrase words: EFF short word list (CC BY 3.0 US). The font and icon licenses are in `assets/`.

## License

[MIT](LICENSE). The bundled fonts, icons and word list keep their own licenses, listed under Credits.
