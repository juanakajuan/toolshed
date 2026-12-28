# Features

Toolshed has 102 tools, matching the 102 that Toolbox for Mac lists. Fix "App Is Damaged" only makes sense on macOS, so its place is taken by Fix App That Won’t Open. `toolshed list` prints them all.

## Known gaps

- [ ] **Remove Background:** weak on extreme close-ups and on gaps between people. A 43 MB model did somewhat better at half the speed.
- [ ] **Blur Faces:** sometimes covers a dog’s face or a hand. Check each result.
- [ ] **PDF to Word:** maths comes out flat, and bullets drawn as shapes are lost.
- [ ] **Merge PDFs:** some links inside the merged files may break.
- [ ] **Organize Downloads:** can’t sort Firefox downloads, because Firefox doesn’t record where a file came from.
- [ ] **Mouse Fixes, Hidden Settings:** KDE Plasma only. Presentation Mode hides icons and panels only there.
- [ ] **Uninstall App:** pacman and Flatpak only.
- [ ] **Command line and MCP:** 59 tools. Tools with their own screen need the window.
- [ ] **Spanish:** error messages, some status lines and the row titles of the list-style Linux tools are still in English.

## Not tried for real yet

These were tested with stand-ins only.

- [ ] **Summarize, Translate, Ask a Document:** a fake Ollama server, no real model.
- [ ] **Download Video:** a local server, no real site.
- [ ] **Record Audio:** a virtual microphone.
- [ ] **Clean Keyboard:** a virtual keyboard.
- [ ] **Eject All Disks, Uninstall App, Reset Permissions:** stub programs.
- [ ] **Display Control, Mouse Fixes, Presentation Mode, Hidden Settings:** real values read, or a stand-in desktop. Nothing changed on a real one.
- [ ] **Battery Health:** made-up battery data.
- [ ] **Tray icon, global shortcut, Dolphin menu:** a private session with a stand-in tray and portal. The menu was not opened in Dolphin.
- [ ] **File pickers, and dragging files in from a file manager.**
