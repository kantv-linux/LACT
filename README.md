# Linux GPU Info & Monitor

[![Translation status](https://translate.fedoraproject.org/widget/lact/svg-badge.svg)](https://translate.fedoraproject.org/engage/lact/)

<p align="center">
  <img src="res/io.github.ilya_zlobintsev.LACT.png" alt="icon" width="120px"/>
</p>

A **read-only** GPU information and system load monitoring tool for AMD, Nvidia
and Intel GPUs on Linux.

This is a fork of [LACT](https://github.com/ilya-zlobintsev/LACT) with all
write/control functionality (overclocking, fan control, profiles, power limits)
and the privileged background service removed. The application probes the GPU
in-process as your own user — there is no daemon, no polkit prompt and no
root requirement.

| GPU info                          | Historical data                   |
| ----------------------------------| ----------------------------------|
| ![image](./res/screenshots/1.png) | ![image](./res/screenshots/5.png) |

### Features:

- #### Detailed GPU information reporting
  - Name and manufacturer
  - VBIOS info
  - VRAM info (Type/Manufacturer/Bus)
  - Hardware unit info (CUs/SMs/EUs, ROP count)
  - Resizable BAR status
  - Vulkan features and extensions
- #### Monitoring
  - Configurable historical charts for power/thermals/frequency/fan speed
  - Throttling info
  - Data CSV export
  - Per-process GPU usage
- #### Displays and software info
  - Connected displays (EDID, connector, link info)
  - Vulkan/OpenCL driver information
- #### Debug snapshot export
  - Local diagnostic archive (sysfs + logs) for bug reports — never uploaded anywhere

# Quick links

- [Installation](#installation)
- [Hardware support](./docs/Hardware-Support.md)
- [Frequently asked questions](./docs/Frequently-asked-questions.md)
- [Contribute code](./docs/CONTRIBUTING.md)
- [Contribute translations](#localization)
- [Support the project](#support-the-project)

# Installation

- Arch Linux: `pacman -S lact` (or build from source).
- Debian/Ubuntu/Derivatives: Download a .deb from
  [releases](https://github.com/ilya-zlobintsev/LACT/releases/).
- Fedora: download an RPM from
  [releases](https://github.com/ilya-zlobintsev/LACT/releases/).
- Flatpak: Available on [Flathub](https://flathub.org/apps/io.github.ilya_zlobintsev.LACT) and in [releases](https://github.com/ilya-zlobintsev/LACT/releases/).

  See the [Flatpak documentation](./flatpak/README.md) for additional notes.
- Build from source (see below).

Note: Nvidia support requires the Nvidia proprietary driver with CUDA libraries
installed.

# Usage

Just launch the GUI — no service setup is needed:

```
lact
```

The tool runs entirely in your user session. Some advanced read-only details
(full VBIOS dump, display link speed, Intel GPU busy%) live in debugfs and are
only visible when readable (e.g. as root); everything else works unprivileged.

# Building from source

Dependencies:

- rust 1.97+
- gtk 4.14+
- libadwaita 1.5+
- git
- pkg-config
- clang
- make
- hwdata
- libdrm
- libdisplay-info

Optional Dependencies:
- vulkan-tools
- clinfo

Command to install all dependencies:

- Fedora:
  `sudo dnf install rust cargo make git clang gtk4-devel libadwaita-devel libdrm-devel vulkan-tools libdisplay-info-devel clinfo`
- Arch:
  `sudo pacman -S --needed base-devel git clang make rust gtk4 libadwaita hwdata vulkan-tools clinfo libdisplay-info`

Steps:

- `git clone https://github.com/ilya-zlobintsev/LACT && cd LACT`
- `make`
- `sudo make install`

Headless build with no GUI (CLI only):

```
make build-release-headless
```

# CLI

- List system GPUs:

  `lact cli list-gpus`

  Example output:

  ```
  0: 10DE:2704-1462:5110-0000:09:00.0 (GeForce RTX 4080) [Dedicated]
  ```
- Getting GPU information:

  `lact cli info`
- Getting GPU stats:

  `lact cli stats`
- Generate a debug snapshot:

  `lact cli snapshot`

# Reporting issues

When reporting issues, please include your system info and GPU model.
Reports should follow [Contribution guidelines](./docs/CONTRIBUTING.md)

If you're having a display or detection issue, it's highly recommended to
include a debug snapshot in the bug report. You can generate one using the
option in the dropdown menu (or `lact cli snapshot`).

The snapshot is a local archive which includes the SysFS that the tool reads
from the GPU. It is written to `/tmp` with owner-only permissions and is never
uploaded anywhere automatically — attach it to the report yourself.

If there's a crash, run `lact gui` from the command line to get GUI logs and
see `dmesg` for kernel logs that might include information about driver and
system issues.

# Localization

You can contribute translations to LACT using [Weblate](https://translate.fedoraproject.org/engage/lact/).

# Support the project

If you wish to support the project, you can do so via Patreon:
https://www.patreon.com/IlyaZlobintsev

Or using cryptocurrency:
- BTC: `12FuTXZzd5peGb7QfoRkXaLnbJ1DNVW4pP`
- ETH: `0x80875173316aa6317641bfbc50644e7ca74d6b6d`
- XMR: `42E93NZXM7STBUsnMRGNyxKryFVgpHKNP6aza94C5hn17j2W7zUnFHe7ASQzB3KorYYnsaVzWUyHHVYfcTLQRtB63qkv5jE`

# Other tools

Here's a list of other useful tools for AMD GPUs on Linux:

- [amdgpu_top](https://github.com/Umio-Yasuno/amdgpu_top) - tool for detailed
  real-time statistics on AMD GPUs
- [CoreCtrl](https://gitlab.com/corectrl/corectrl) - GPU/CPU configuration
  tool with a Qt UI (includes write/overclocking features)
