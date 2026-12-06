# Changelog

All notable changes to Riku are listed here, newest first.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Riku is alpha: until 1.0, a minor version can change behavior and output.

## [Unreleased]

## [0.1.0] - 2026-12-05

First release. Version numbering starts here: the pre-releases published before this date (numbered 0.1.0 to 0.2.1) were withdrawn and are superseded by this one.

### Added

- **Schematics (Xschem `.sch`):** added, removed and renamed components, and components with changed values, with each parameter before and after. Added and removed nets. A purely visual rearrangement (Move All) is recognized as cosmetic.
- **Layouts (GDSII, OASIS, Magic `.mag`):** which area changed, on which layer and in which cell, including changes from an instanced sub-cell. Magic layers by name, sub-cells from the same commit, and ports. Cell renames, metal fill, and cosmetic changes below an area threshold.
- **Transistors** in SKY130, GF180MCU and IHP SG13G2: model, W and L recognized from the PDK rules, and which ones changed.
- **Nets, opens and shorts** between two versions, with their location, including shorts that only appear in a parent cell. Nets are extracted per cell and cached in memory and on disk, so a whole 1 KB OpenRAM macro (127,628 transistors) takes a few seconds.
- **LVS (`riku lvs`)** between an Xschem schematic and its layout, on disk or at a commit:
  - **Manual links** (the default), stored in `lvs/<cell>.toml` and versioned with the design, with `--suggest` and `--update`.
  - **Netgen** (`--netgen`), with Riku's own schematic netlister.
  - **LVS in history:** `riku log --lvs` and `riku status --lvs`, with a cache by dependencies.
- **Simulations (ngspice `.raw`):** which signals changed and by how much (maximum Δ, RMS, % of range), with numerical noise filtered out. Computed signals with ngspice syntax (`--expr`).
- **Commands:** `status`, `diff`, `show`, `log` (with `--graph`), `lvs`, `render`, `doctor`, `demo`, `completions`, `open`, `gui` and `about`, plus an interactive shell. Text or JSON output (`riku-diff/v2`, `riku-log/v2`, `riku-status/v2`) and exit codes for CI.
- **Images:** `riku render` and `-f png|svg`, with `--signal` and `--analysis` for waveforms, and `--show-devices` and `--net` for layouts in `riku render`.
- **Desktop viewer:** both versions with an overlaid diff, schematic hierarchy, the commit history, a whole-repository diff and an LVS view with a Links tab. In layouts there is a Transistors layer, the net under the cursor, click-to-highlight of a whole net, and a layer legend.
- **Git LFS is recognized:** a file stored as an LFS pointer is reported as not compared.
- **Demo projects:** `riku demo ota`, `inversor`, `sram` and `chip`.
- English by default, Spanish with `RIKU_LANG=es` or from the viewer's settings.
- Documentation in English for users and contributors.
- A single Linux x86_64 executable that depends only on glibc, distributed as `.tar.gz` and `.deb` with an install script.

[Unreleased]: https://github.com/riku-chip/riku_chip/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/riku-chip/riku_chip/releases/tag/v0.1.0
