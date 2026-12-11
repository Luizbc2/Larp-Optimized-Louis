# Larp-Optimized-Louis

A Windows x64 build of the LARP AMD 4.6 compatibility layer, focused on Radeon GPUs, DirectX 12, and the Series S rendering profile. **v1** is a preview based on the private build at `143f497025d37e72df43c3296f36f6ae06a74081`.

## Install

1. Download the Windows overlay from **Releases** and extract it into a compatible LARP AMD 4.6 runtime directory. The base runtime supplies SDL3, the DirectX 12 Agility SDK, and AMD FidelityFX.
2. Open `Play-Larp-Optimized-Louis.cmd`. On the first run, enter the folder containing `game_scarlett_master.exe` from your own game installation. You can also set the path in `game-dir.txt`.
3. Let the pipeline preparation finish. This build starts with the Series S profile, 1080p output and native XeSS Frame Generation 2×. The launcher fetches the Intel XeSS SDK from Intel's release if the runtime is missing.

The project ships compatibility-layer code, its executable, and replacement shaders built from the published source. The overlay uses the standard shader translator for title-specific compute shaders. The game and the third-party runtime libraries come from their respective providers. Keep your save data in `data/` when updating.

## What changed in v1

- DirectStorage can start older batches first and overlap heavier decodes with shorter reads in the same batch.
- Texture invalidation uses an address index. Retired mip accounting updates incrementally under memory pressure.
- Ray-tracing index reads reuse scratch memory, and previously recorded slow pipeline states move earlier in the menu warm-up.
- Native XeSS 2× handles frame generation. The launcher records errors and frame timing under `logs/`.

The reference hardware is a Ryzen 5 5600X, Radeon RX 6750 XT, and 16 GB RAM. The available sessions used different render settings and routes. Performance relative to earlier builds remains unverified in a controlled test. For comparisons, repeat the same route with the same FSR preset and report base FPS, displayed FPS, and long frame times.

## Build from source

Install the Rust toolchain pinned in `rust-toolchain.toml`, Visual Studio C++ Build Tools and a Windows SDK with DXC. In an x64 developer PowerShell:

```powershell
$env:LARP_RELEASE_VERSION = 'Larp-Optimized-Louis-v1'
cargo build --release --locked -p larp
cargo test --release --locked -p larp-gpu -p larp-hle --lib
```

The executable is at `target/release/larp.exe`. The build generates replacement shaders in `target/shader-replace`. In an existing AMD 4.6 runtime, use `bin/larp-louis.exe` for the executable, `bin/shader-replace/` for the generated replacements, `release/launch-louis.ps1` in `bin/`, and the CMD file beside `bin/`.

## Guia rápido em PT-BR

Extraia o ZIP na pasta de um runtime LARP AMD 4.6 compatível. Abra `Play-Larp-Optimized-Louis.cmd`, informe a pasta da sua instalação do jogo quando solicitado e aguarde a preparação das pipelines. O launcher seleciona DirectX 12, Series S e XeSS 2×. Para reportar travadas, mande o modelo da GPU, a versão do driver e o log da sessão após revisar seus caminhos pessoais.

## License and credits

GPL-3.0-or-later. See [LICENSE](LICENSE). This preview is based on [larp-amd](https://github.com/iceboerg00/larp-amd) and [VIctory](https://github.com/Marvisak/VIctory). It includes work adapted from [BandAid](https://github.com/dasidk/bandaid), [DropItLikeItsHot](https://github.com/RicerBoy/DropItLikeItsHot) and [larp-amd-enhanced](https://github.com/llama-spec/larp-amd-enhanced), also used by [San AMD Enhanced](https://github.com/san7712/San-AMD-Enhanced). See source headers and documentation for additional upstream notices.
