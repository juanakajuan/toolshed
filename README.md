# Toolshed

102 small file, media, PDF, text and developer tools in one window, for Linux. Written in Rust with [GPUI](https://www.gpui.rs).

![Home page](docs/home.png)

A personal project. The layout is inspired by [Toolbox for Mac](https://mactoolbox.app). Toolshed is not affiliated with it and shares no code or assets with it.

## Run

```sh
cargo run --release                          # the home page
cargo run --release -- compress-video a.mov  # one tool, with files
cargo run --release -- --quick               # the quick launcher
./scripts/deploy.sh                          # adds it to ~/.local/bin, the app menu and Dolphin's right-click menu
```

Results go straight into Downloads by default, or into the folder you choose in Settings. Settings can also give each kind of result its own folder, such as Videos or Pictures, and turn on a dated folder for each run.

Tools that make files never change the originals. These tools do change or remove things, and ask or offer Undo first:

- Batch Rename and Organize Downloads rename and move files, with Undo.
- Find Duplicates and Uninstall App move files to the Trash. Uninstall App also removes the app.
- Storage Explorer moves files to the Trash. Clearing caches and emptying the Trash can't be undone.
- Fix App That Won't Open can make a file runnable.

## Command line and AI agents

```sh
toolshed list                                    # every tool
toolshed run compress-images --help              # the options of a tool
toolshed run compress-images -o small *.jpg      # runs without a window
toolshed mcp                                     # an MCP server over standard input and output
```

## What goes online

Only these tools, and only when you use them:

- Download Video and Web Page to PDF open the links you give them.
- Coordinate Picker loads its map and search from OpenStreetMap.
- Network Speed Test uses speed.cloudflare.com and up to 450 MB.
- Transcribe and Text to Speech download a model or voice the first time.

## Programs it uses

A tool whose program is missing says so when you run it.

| Program | Used for |
| --- | --- |
| ffmpeg | Video and audio |
| ImageMagick | Images |
| Poppler, Ghostscript | PDFs |
| Tesseract and a language, such as `tesseract-data-eng` | Reading text in images |
| LibreOffice | Word, PowerPoint and Excel files |
| Chromium, Chrome or Brave | Markdown to PDF, Web Page to PDF |
| bsdtar (libarchive) | Archives |
| ZBar | Reading QR codes and barcodes |
| Ollama and a model, such as `gemma3:4b` | Summarize, Translate, Ask a Document |
| `python-openai-whisper` or whisper.cpp | Transcribe, automatic subtitles |
| `piper-tts` or `espeak-ng` | Text to Speech |
| yt-dlp | Download Video |
| Spectacle or an xdg desktop portal | Screenshot, Capture Text, Color Picker, Record Screen |
| GStreamer with `gst-plugin-pipewire` and the base, good and ugly plugins | Record Screen on Wayland |
| `libpulse`, `pipewire-audio` | Record Audio |
| `wl-clipboard`, or `xclip` on X11 | Clipboard History, Copy Image |
| NetworkManager | Wi-Fi passwords |
| systemd, and kde-inhibit on KDE | Keep Awake, Login & Background Items |
| `curl` | Coordinate Picker, Network Speed Test, voices, Ollama |
| `udisks2`, `upower`, `ddcutil`, `flatpak`, `pacman-contrib`, `polkit`, `binutils` | Linux tools |

Clean Keyboard needs your user in the `input` group. The tool shows how.

## Add a tool

1. Write a `BatchSpec` (files in, files out) or `TextSpec` (text in, text out) in `src/tools/`. Its options are a table, and the screen is made from it.
2. Add a line to `TOOLS` in `src/catalog.rs`.

Tools that need their own screen go in `src/ui/screens/`.

Known gaps are listed in [FEATURES.md](FEATURES.md). After adding text, run `scripts/missing-strings.py` to see what has no Spanish yet.

## Credits

Fonts: Inter, JetBrains Mono, Dancing Script and Mrs Saint Delafield (SIL Open Font License), Homemade Apple (Apache 2.0). Icons: Lucide (ISC). Passphrase words: EFF short word list (CC BY 3.0 US). Models: YuNet for faces (MIT), U-2-Net for backgrounds (Apache 2.0). The font, icon and model licenses are in `assets/`.

## License

[MIT](LICENSE). The bundled fonts, icons, models and word list keep their own licenses, listed under Credits.
