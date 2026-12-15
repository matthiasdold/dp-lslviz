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
| `lsl.dll` | the official [liblsl](https://github.com/sccn/liblsl) library, unchanged |
| licenses | dp-lslviz (MIT), liblsl (MIT), third-party notices |

To update, replace the folder. To uninstall, delete it, and `%APPDATA%\dp-lslviz\` if you also want to remove the settings.

## Scoop

A [Scoop](https://scoop.sh) bucket will follow with the first release. It installs without admin rights and updates with `scoop update`.

## On first start

!!! warning "SmartScreen: \"Windows protected your PC\""
    dp-lslviz isn't code-signed yet, so Windows warns about programs downloaded with a browser. Click **More info**, then **Run anyway**.

!!! info "\"liblsl could not be loaded\" … `VCRUNTIME140_1.dll`"
    liblsl needs the Microsoft Visual C++ runtime, which most PCs already have. If it is missing, install the current [Visual C++ Redistributable (x64)](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist).

!!! info "Firewall prompt"
    Showing streams makes only outgoing connections. When you start an **XDF playback**, dp-lslviz publishes streams itself, and the Windows firewall may ask for access. Allow it on **private** networks.

## Where things are stored

| What | Where |
|---|---|
| Settings (theme, default and recent workspaces) | `%APPDATA%\dp-lslviz\settings.yaml` |
| Workspaces | wherever you save them (`*.workspace.yaml`) |

## Remote Desktop and PCs without a GPU

Without a usable GPU, for example in a Remote Desktop session, dp-lslviz renders in software (Windows' WARP) and caps itself at 30 frames per second. This is slower, but it works.
