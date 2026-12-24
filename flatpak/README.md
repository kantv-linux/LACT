# Flatpak information

LACT is available as a Flatpak package.

This is a read-only GPU info and monitoring tool: it probes the GPU in-process
and does **not** install or require any system service, polkit policy or extra
sandbox permissions beyond device access. Just install and run it.

## Local build

The flatpak build needs `./flatpak/generated-sources.json`, which is generated from `Cargo.lock` in CI. It is not committed to the repo.

To build locally, generate it with [flatpak-cargo-generator](https://pypi.org/project/flatpak-cargo-generator/) from flatpak-builder-tools:
```
pip install flatpak-cargo-generator
flatpak-cargo-generator -o flatpak/generated-sources.json Cargo.lock
```

Then, you can use flatpak-builder to build and install LACT:
```
flatpak-builder --install-deps-from=flathub build/ flatpak/io.github.ilya_zlobintsev.LACT.yaml --force-clean
```
