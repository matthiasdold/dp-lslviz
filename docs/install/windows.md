# Install on Windows

Windows 10 and 11 (64-bit). Admin rights aren't needed.

## Portable zip

1. Download `dp-lslviz-<version>-windows-x86_64.zip` from the [releases](https://github.com/matthiasdold/dp-lslviz/releases).
2. Unzip it anywhere, for example to `C:\Tools\dp-lslviz`. This also works offline: copy the folder with a USB stick.
3. Start `dp-lslviz.exe`.

The folder contains:

| File | What it is |
|---|---|
| `dp-lslviz.exe` | the app |
| `dp-lslviz-cli.exe` | the same program for a terminal: `dp-lslviz-cli list`, `dp-lslviz-cli monitor`, `--help`, log output |
| `xdf-replay.exe` | republishes an XDF file without a window: `xdf-replay recording.xdf --speed 1 --loop` |
| `lsl.dll` | the official [liblsl](https://github.com/sccn/liblsl) library, unchanged |
| `msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` | Microsoft's Visual C++ runtime, which `lsl.dll` needs; included so that no installation with admin rights is needed |
| `README.txt`, licenses | short instructions; dp-lslviz (MIT), liblsl (MIT), the Rust crates inside, the Microsoft runtime |

Keep the files together: the executables find `lsl.dll` next to them.

To update, replace the folder. To uninstall, delete it, and `%APPDATA%\dp-lslviz\` if you also want to remove the settings.

## Scoop

[Scoop](https://scoop.sh) installs without admin rights, adds a Start-menu entry, and updates with one command. In PowerShell:

```powershell
scoop bucket add dp-lslviz https://github.com/matthiasdold/dp-lslviz
scoop install dp-lslviz/dp-lslviz
```

Start **dp-lslviz** from the Start menu. `dp-lslviz-cli` and `xdf-replay` are on the PATH. Update with `scoop update dp-lslviz`, remove with `scoop uninstall dp-lslviz`.

Scoop downloads dp-lslviz from this project's releases and liblsl from [liblsl's own releases](https://github.com/sccn/liblsl/releases), and checks both against SHA-256 checksums.

## On first start

!!! warning "SmartScreen: \"Windows protected your PC\""
    dp-lslviz isn't code-signed yet, so Windows warns about programs downloaded with a browser. Click **More info**, then **Run anyway**.

!!! info "\"liblsl could not be loaded\" … `VCRUNTIME140_1.dll`"
    liblsl needs Microsoft's Visual C++ runtime. The zip and Scoop bring it along, next to `lsl.dll`. If you see this message, one of the three runtime DLLs was deleted or left behind when copying: copy the whole folder again, or install the [Visual C++ Redistributable (x64)](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist).

!!! info "Firewall prompt"
    Showing streams makes only outgoing connections. When you start an **XDF playback**, dp-lslviz publishes streams itself, and the Windows firewall may ask for access. Allow it on **private** networks.

## Where things are stored

| What | Where |
|---|---|
| Settings (theme, default and recent workspaces) | `%APPDATA%\dp-lslviz\settings.yaml` |
| Workspaces | wherever you save them (`*.workspace.yaml`) |

## Remote Desktop and PCs without a GPU

Without a usable GPU, for example in a Remote Desktop session, dp-lslviz renders in software (Windows' WARP) and caps itself at 30 frames per second. This is slower, but it works.
