# Not in Toolshed yet

Toolbox for Mac lists 102 tools. Toolshed has 54 of them. The other 48 are below, then the parts missing from tools that are included. Mark the ones you want.

Size is a guess at the work: **S** fits the existing screens, **M** needs its own screen, **L** needs a new engine, an AI model or deep desktop access.

## Video (6)

- [ ] **Download Video** (S): save videos from YouTube, X and others. Needs yt-dlp.
- [ ] **Media Info** (S): codec, resolution, frame rate, bitrate and metadata.
- [ ] **Replace Audio** (S): put music or narration under a video, or mix it in.
- [ ] **Crop & Rotate Video** (M): needs a crop frame over the picture.
- [ ] **Burn In Subtitles** (S from an SRT file, L with automatic captions).
- [ ] **Record Screen** (L): a display, window or area, with sound.

## Audio (1)

- [ ] **Record Audio** (M): record your voice.

## Images (7)

- [ ] **Color Picker** (S): pick a color on screen, copy as HEX, RGB, HSL or code.
- [ ] **Beautify Screenshot** (M): background, padding, rounded corners, shadow.
- [ ] **Redact Image** (M): blur, pixelate or black out areas.
- [ ] **Annotate Screenshot** (M): arrows, boxes, text, numbered steps.
- [ ] **Screenshot** (M, L for scrolling pages): area, window or full screen.
- [ ] **Blur Faces** (L): needs a face detection model.
- [ ] **Remove Background** (L): needs a segmentation model.

## Docs (10)

- [ ] **Add Password** (S): protect a PDF, limit printing or copying.
- [ ] **Markdown to PDF** (S)
- [ ] **Web Page to PDF** (S): needs Chromium.
- [ ] **Organize PDF** (M): reorder, rotate and remove pages by thumbnail.
- [ ] **Crop PDF** (M)
- [ ] **Sign PDF** (M): draw or type a signature and place it.
- [ ] **Fill & Flatten Forms** (L)
- [ ] **Redact PDF** (L): the text has to be truly removed, not covered.
- [ ] **PDF to Word** (L): good layout is hard.
- [ ] **Scan Document** (L): find, straighten and clean pages from photos.

## Text & Speech (6)

- [ ] **Capture Text** (M): select a screen area, copy the text in it.
- [ ] **Text to Speech** (M): needs a voice engine such as Piper.
- [ ] **Transcribe** (L): needs a Whisper model.
- [ ] **Translate** (L): needs a local translation model.
- [ ] **Summarize** (L): needs a local language model.
- [ ] **Ask a Document** (L): needs a local language model.

## Files (1)

- [ ] **Organize Downloads** (M): sort downloaded images by the site they came from.

## Mac, called Linux here (15)

- [ ] **Battery Health** (S): capacity, cycles, accessory levels.
- [ ] **Disk Speed Test** (S)
- [ ] **Eject All Disks** (S)
- [ ] **Dead Pixel Test** (S)
- [ ] **Network Speed Test** (M): needs a test server.
- [ ] **Clipboard History** (M): KDE already has Klipper.
- [ ] **Login & Background Items** (M): autostart entries and systemd user services.
- [ ] **Uninstall App** (M): pacman and Flatpak apps with their leftovers.
- [ ] **Presentation Mode** (M): hide icons and panel, silence notifications, stay awake.
- [ ] **Display Control** (M): external monitor brightness over DDC.
- [ ] **Hidden Settings** (M): would be KDE settings here.
- [ ] **Reset Permissions** (M): would be Flatpak and portal permissions here.
- [ ] **Clean Keyboard** (L): Wayland apps can't fully block the keyboard.
- [ ] **Mouse Fixes** (L): KDE settings already cover most of it.
- [ ] **Fix "App Is Damaged"**: macOS only. Nothing to port.

## Developer (2)

- [ ] **Diff Checker** (M): side by side or inline, changed words highlighted.
- [ ] **Coordinate Picker** (L): needs a map, so it would go online.

## Missing parts of tools that are included

- [ ] **Trim Video, Trim Audio:** a timeline to drag. Times are typed for now.
- [ ] **Watermark:** logos, and PDFs and videos. Text on images only for now.
- [ ] **QR Code:** reading codes from images, and Copy Image.
- [ ] **Storage Explorer:** clearing files. It measures and opens folders only.
- [ ] **Merge PDFs:** a bookmark for each file.
- [ ] **Split PDF:** a visual page picker. Ranges are typed for now.
- [ ] **Extract Frames, PDF to Images:** HEIC output.
- [ ] **Convert Documents:** Markdown.
- [ ] **JWT Decoder:** checking HMAC signatures.
- [ ] **Base64:** hex and binary.
- [ ] **Timestamp Converter:** choosing a time zone.
- [ ] **Lorem Ipsum:** Markdown output.
- [ ] **Hash Generator:** several files at once.

## Missing parts of the app itself

- [ ] A quick launcher on a global shortcut
- [ ] A tray icon
- [ ] File manager right-click actions
- [ ] A command line that runs tools without the window. For now it opens a tool with files loaded.
- [ ] An MCP server, so AI agents can use the tools
- [ ] Keeping typed text after closing the app
- [ ] Translations
