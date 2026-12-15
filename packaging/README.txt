dp-lslviz: a fast, light viewer for live LSL streams and XDF recordings
=======================================================================

Documentation: https://matthiasdold.github.io/dp-lslviz/
Source code and issues: https://github.com/matthiasdold/dp-lslviz

Windows
-------
Start dp-lslviz.exe. Keep all files of this folder together: lsl.dll and the
three Microsoft runtime DLLs next to it are needed.

- "Windows protected your PC": dp-lslviz is not code-signed yet. Click
  "More info", then "Run anyway".
- Firewall prompt when you start an XDF playback: allow access on private
  networks (playback publishes LSL streams).
- dp-lslviz-cli.exe is the same program for a terminal: dp-lslviz-cli list,
  dp-lslviz-cli monitor, --help, and log output.
- xdf-replay.exe republishes an XDF file without a window:
  xdf-replay recording.xdf --speed 1 --loop
- Settings: %APPDATA%\dp-lslviz\settings.yaml. To update, replace this
  folder; to uninstall, delete it.

Linux
-----
Start ./dp-lslviz. Keep liblsl.so next to it. Needs glibc 2.35 or newer
(Ubuntu 22.04+), and Vulkan or OpenGL drivers (Mesa). Without a GPU it renders
in software at up to 30 fps. xdf-replay republishes an XDF file without a
window.

macOS
-----
Move dp-lslviz.app to Applications. The app is not signed by a registered
developer yet, so macOS blocks the first start: open System Settings >
Privacy & Security and click "Open Anyway" next to the message about
dp-lslviz (or run: xattr -dr com.apple.quarantine /Applications/dp-lslviz.app).
Allow access to the local network when asked: LSL finds streams through it.
xdf-replay is inside the app:
/Applications/dp-lslviz.app/Contents/MacOS/xdf-replay recording.xdf

Licenses
--------
LICENSE.txt                 dp-lslviz (MIT)
LICENSE-liblsl.txt          liblsl, the official build (MIT; with pugixml,
                            Boost, Loguru)
THIRD-PARTY-LICENSES.txt    the Rust crates compiled into the executables
MSVC-RUNTIME.txt            Windows only: the Microsoft Visual C++ runtime DLLs

The icon is the Dareplane logo (https://github.com/bsdlab/Dareplane),
MIT License, Copyright (c) 2023 bsdlab.
