# Install on macOS

1. Download `dp-lslviz-<version>-macos-universal.zip` from the [releases](https://github.com/matthiasdold/dp-lslviz/releases). It runs on Apple silicon and Intel Macs, macOS 11 and newer.
2. Unzip it and move `dp-lslviz.app` to **Applications**.
3. Start it. Allow access to the **local network** when macOS asks: LSL finds streams through it.

!!! warning "\"dp-lslviz\" can't be opened / Apple could not verify it"
    The app isn't signed by a registered Apple developer or notarized yet, so macOS blocks the first start of a downloaded copy. Open **System Settings → Privacy & Security**, scroll to the message about dp-lslviz and click **Open Anyway**. Or, in a terminal:
    ```sh
    xattr -dr com.apple.quarantine /Applications/dp-lslviz.app
    ```

`xdf-replay`, which republishes an XDF file without a window, is inside the app:

```sh
/Applications/dp-lslviz.app/Contents/MacOS/xdf-replay recording.xdf --speed 1
```
