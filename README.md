# Larp-Optimized-Louis V2

Camada de compatibilidade para Windows x64 com DirectX 12, perfil Series S e foco em Radeon. [Baixe o ZIP da V2](https://github.com/Luizbc2/Larp-Optimized-Louis/releases/download/v2/Larp-Optimized-Louis-v2-Windows-x64.zip) ou consulte as [notas da versão](https://github.com/Luizbc2/Larp-Optimized-Louis/releases/tag/v2).

## Como instalar

1. Extraia o ZIP inteiro em uma pasta gravável e separada do código-fonte, da V1 e do jogo. Guarde uma cópia de seus dados antes de atualizar.
2. Abra `Play-Larp-Optimized-Louis.cmd`. Informe a pasta da sua própria instalação que contém `game_scarlett_master.exe`. O launcher salva o caminho em `game-dir.txt`.
3. Na primeira abertura, reserve cerca de 204 MB de download. O launcher busca as bibliotecas ausentes nos arquivos do [LARP AMD 4.6](https://github.com/iceboerg00/larp-amd/releases/tag/amd-4.6) e do [Intel XeSS 3.0.2](https://github.com/intel/xess/releases/tag/v3.0.2). Ele valida o SHA-256 dos dois arquivos antes de extrair as dependências de cada um. Não substitui bibliotecas já instaladas.
4. Aguarde a preparação de pipelines. O jogo, os saves e os caches não acompanham o ZIP. Os dados criados pela V2 ficam em `data`, `cache` e `logs` na pasta de instalação.

## XeSS pelo F10

O launcher pede XeSS 2× a cada abertura. Pressione **F10**, escolha **Frame generation**, aperte **A** ou **Enter**, selecione com as setas e confirme com **A** ou **Enter**. **B** cancela. Desligado e 2× ficam disponíveis quando o XeSS inicializa. O 3× aparece quando o provedor aceita gerar dois quadros por intervalo. Evite combinar com outro gerador externo.

Na RX 6750 XT testada, a interface padrão aceita até 2×. O modo experimental AMD adapta o agendamento de quadros do [Veyra NRVideo 2.2.5](https://github.com/Likely7/Veyra-NRVideo/releases/tag/v2.2.5) ao renderizador da V2. Ele altera a operação do XeSS em memória. **Os [termos padrão da Intel](https://github.com/intel/xess/blob/v3.0.2/LICENSE.txt) proíbem essa alteração inclusive durante a execução.** O atalho `XeSS-3x-Experimental.cmd` é reservado a quem dispõe de autorização separada da Intel. O arquivo da DLL permanece intacto. Se o SDK ou a placa não oferecerem suporte, a opção 3× pode ficar indisponível.

## O que mudou desde a V1

- O menu F10 controla o limite de FPS, a resolução, o upscaler, a nitidez e os detalhes da imagem. A resolução muda na próxima abertura.
- O carregamento de texturas antecipa níveis de detalhe, reaproveita leituras e ajusta o alcance sob pressão de memória. A GPU pode reorganizar texturas compatíveis.
- A preparação de pipelines usa os atrasos registrados nas sessões recentes para dar prioridade às combinações que provocaram esperas.
- A geração de quadros usa os vetores de movimento e a profundidade do renderizador. A troca pelo F10 reinicia o histórico temporal.

A contagem de quadros apresentada pelo SDK foi verificada em uma janela de teste DirectX 12. Para avaliar fluidez, compare o mesmo trajeto e configuração gráfica com e sem geração. O 3× pode aumentar carga, latência e artefatos. Ainda não há medição controlada de ganho de FPS base desta versão em gameplay.

## Building on Windows x64

Use the toolchain in `rust-toolchain.toml`, Visual Studio C++ Build Tools and a Windows SDK with DXC. In a developer PowerShell run

```powershell
$env:LARP_RELEASE_VERSION = 'louis-v2'
cargo build --release --locked -p larp
cargo test --release --locked -p larp-gpu -p larp-hle --lib
```

For a standalone installation outside the repository, copy `target/release/larp.exe` to `bin/larp-louis.exe`, `target/shader-replace` to `bin/shader-replace`, and the PowerShell scripts from `release` to `bin`. Copy the CMD files to the folder containing `bin`. Start `Play-Larp-Optimized-Louis.cmd` with your own game files. The optional AMD compatibility path requires separate Intel authorization.

## License and credits

GPL-3.0-or-later. See [LICENSE](LICENSE). Louis is based on [larp-amd](https://github.com/iceboerg00/larp-amd) and [VIctory](https://github.com/Marvisak/VIctory). It includes work adapted from [BandAid](https://github.com/dasidk/bandaid), [DropItLikeItsHot](https://github.com/RicerBoy/DropItLikeItsHot) and [larp-amd-enhanced](https://github.com/llama-spec/larp-amd-enhanced), also used by [San AMD Enhanced](https://github.com/san7712/San-AMD-Enhanced). See source headers and documentation for additional upstream notices.

See the [Veyra attribution and compatibility notes](https://github.com/Luizbc2/Larp-Optimized-Louis/blob/v2/crates/larp-gpu/veyra/NOTICE.md) and the licenses for D3D12 Memory Allocator and NVIDIA Image Scaling in the source tree.
