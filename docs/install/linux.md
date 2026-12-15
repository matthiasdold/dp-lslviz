# Install on Linux

Release archives will follow with the first release. Until then, [build from source](source.md).

The archive will contain `dp-lslviz` and the official `liblsl.so`, built for glibc 2.35 (Ubuntu 22.04) and newer.

What the system needs:

- Vulkan or OpenGL drivers (Mesa on most systems). Without a GPU, dp-lslviz renders in software (llvmpipe) at up to 30 fps.
- `xdg-desktop-portal`, for the file dialog. Without it, you can still type a path.
