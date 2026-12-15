# Troubleshooting

## "liblsl could not be loaded"

The message lists every place that was tried and why each one failed.

- **Windows, `VCRUNTIME140_1.dll` missing:** install the current [Visual C++ Redistributable (x64)](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist).
- **Moved the executable?** `lsl.dll` / `liblsl.so` / `liblsl.dylib` must stay next to it, or point to it with `--liblsl <path>` or `LSLVIZ_LIBLSL`.
- **From source:** run `cargo fetch-liblsl` once.

## No streams found

- Is the stream on the network? `dp-lslviz list` (Windows: `dp-lslviz-cli list`) shows what LSL sees.
- Firewalls and VPNs can block LSL's discovery. Both PCs should be on the same subnet, and the network should be marked **private** on Windows.
- Some networks block multicast. LSL then needs a config file (`lsl_api.cfg`) listing the other PCs; see the [LSL documentation](https://labstreaminglayer.readthedocs.io/info/network-connectivity.html).

## Slow drawing, or the status bar says "software"

There is no usable GPU (Remote Desktop, a VM, missing drivers), so dp-lslviz renders on the CPU and caps at 30 fps. Install the GPU driver, or use fewer or smaller tiles.

## High CPU

- Lower the frame-rate cap in the Display panel.
- Use fewer TFR tiles, or coarser TFR steps.
- Keep the playback speed low.
- Check with `dp-lslviz monitor` whether ingest alone is already high.

## `dp-lslviz.exe` prints nothing in a terminal (Windows)

`dp-lslviz.exe` is a GUI program and has no console. Use `dp-lslviz-cli.exe` for `--help`, `list`, `monitor` and log output.

## Logs

`--log-level debug` prints details to the terminal. `--log-tcp` sends log records to a Python logging receiver (`logging.handlers.SocketHandler` format, default `localhost:9020`).
