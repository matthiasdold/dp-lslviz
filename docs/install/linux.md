# Install on Linux

1. Download `dp-lslviz-<version>-linux-x86_64.tar.gz` from the [releases](https://github.com/matthiasdold/dp-lslviz/releases).
2. Unpack it, for example into `~/opt`:
   ```sh
   tar -xzf dp-lslviz-<version>-linux-x86_64.tar.gz -C ~/opt
   ```
3. Start `~/opt/dp-lslviz-<version>-linux-x86_64/dp-lslviz`.

The folder holds `dp-lslviz`, `xdf-replay` (republishes an XDF file without a window), the official `liblsl.so`, and the license files. Keep `liblsl.so` next to the executables. The build is for glibc 2.35 (Ubuntu 22.04) and newer, on x86-64.

What the system needs:

- Vulkan or OpenGL drivers (Mesa on most systems). Without a GPU, dp-lslviz renders in software (llvmpipe) at up to 30 fps.
- `xdg-desktop-portal`, for the file dialog. Without it, you can still type a path.

Other architectures, and distributions with an older glibc: [build from source](source.md).
