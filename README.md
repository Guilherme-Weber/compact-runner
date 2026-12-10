# compact-runner

Utilitário CLI/TUI em Rust para executar `compact.exe` no Windows **pasta por pasta em modo Administrador**, com **1 processo ativo por disco em paralelo** (`C:`, `D:`, `E:`, `F:`), **menu inicial interativo** (com suporte a colar caminho de pasta específica), **auto-updater via GitHub Releases**, **uma caixa de log ao vivo por disco** na TUI, **painel de status da run abaixo** e relatório consolidado de espaço economizado.

## Configuração (`compact-runner.toml` na pasta do `.exe`)

Ao abrir, o programa lê (ou cria automaticamente, se não existir) `compact-runner.toml` **na mesma pasta do `compact-runner.exe`**:

- **Disco `C:`**: `compact /C /S /A /I /EXE:XPRESS4K` em todas as pastas de 1º nível, exceto `Windows`, `PerfLogs`, `OneDriveTemp`, `TEMP` e as subpastas do Windows dentro de `Program Files`, `Program Files (x86)` e `ProgramData` (o app expande automaticamente essas pastas e compacta só os programas de terceiros).
- **`C:\Modding`, `C:\Programs` e `C:\SteamGames`**: `compact /C /S /A /I /EXE:LZX`, por regras `[[folders]]`.
- **Discos `D:`, `E:`, `F:`**: `compact /C /S /A /I /EXE:LZX` (excluindo `D:\WindowsApps` e `D:\Program Files\ModifiableWindowsApps`).
- **`scripts/uncompact-excluded.ps1`**: lê o `compact-runner.toml` e descompacta (`compact /U /S /A /I /Q /EXE`) todas as pastas marcadas em `excludes` para alinhar o disco com a configuração (`-DryRun` para simular antes).
- **`[[folders]]`** (opcional): define o algoritmo de uma pasta e de todas as subpastas dela; entre regras aninhadas, a mais específica vence. Uma regra dentro de outra pasta do plano divide essa pasta-pai: os arquivos soltos dela viram uma tarefa sem `/S` e cada subpasta é compactada separadamente, para que a regra interna não seja sobrescrita nem ignorada. Regras para pastas inexistentes, excluídas ou dentro de junctions geram aviso no dry-run e no log do disco (as exclusões sempre prevalecem).
- **Validação**: chaves desconhecidas no arquivo (por exemplo, `exludes` digitado errado) interrompem a execução com erro, em vez de serem ignoradas; regras `[[folders]]` precisam de caminho absoluto com letra de unidade e não podem se repetir, e `update_repo` precisa estar no formato `dono/repositorio`.
- **`auto_update` / `update_repo`**: verifica automaticamente novas releases no GitHub logo ao abrir (download HTTPS via WinHTTP, conferência obrigatória de SHA-256 e troca atômica preservando o `compact-runner.toml`).

## Fluxo ao abrir (`.\compact-runner.exe`)

Logo ao abrir, o programa inicia a verificação de atualização em segundo plano e pergunta:

1. **`[1] Compactar todas as pastas (padrão)`** — basta pressionar `Enter` para rodar todos os discos/pastas configurados no `compact-runner.toml`.
2. **`[2] Compactar uma pasta específica`** — aceita colar (`Ctrl+V` / `Win+V` / botão direito / `Shift+Ins`, inclusive com aspas do *"Copiar como caminho"* do Explorer), detecta automaticamente o algoritmo do disco daquela pasta (`Tab` alterna entre `XPRESS4K / XPRESS8K / XPRESS16K / LZX`) e compacta a pasta escolhida.
3. **`[3] Descompactar pastas excluídas (seguir config)`** — executa `compact /U /S /A /I /EXE` em paralelo por disco em todas as pastas listadas em `excludes` no `compact-runner.toml` (pastas do Windows, etc.), com as mesmas caixas de log e progresso de subpastas (também via `--uncompact-excluded`).
4. **`[4] Sair`** — fecha o programa.

## Compilação, Testes e Empacotamento

```powershell
# Formatação e lint obrigatórios antes de qualquer commit
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings

# Testes unitários, testes de renderização TUI (TestBackend), updater e integração paralela
cargo test --locked

# Auditoria de dependências (avisos como yanked e unmaintained também falham: .cargo/audit.toml)
cargo audit
cargo audit -f fuzz/Cargo.lock

# Gerar o executável portátil `compact-runner.exe` na raiz + ZIP em `dist/` (PowerShell 7)
pwsh -File scripts/package.ps1
```

O executável `compact-runner.exe` inclui manifesto UAC (`requireAdministrator`), hardening `/DEPENDENTLOADFLAG:0x800` e é compilado com `--remap-path-prefix` (sem vazar caminhos locais).

Regras de arquitetura são verificadas pelo compilador e pelo clippy, não só documentadas:
`unsafe` é negado no crate e liberado apenas nos adaptadores Win32 (`platform`, `winhttp`), e o
`clippy.toml` restringe a pontos autorizados a criação de processos filhos (Job Object), a
abertura do terminal (`TerminalSession`), o panic hook, `process::exit`, `thread::sleep` e
`LoadLibrary*`. A mensagem do lint diz o que usar no lugar.

### Análise de regressão

`scripts/regression.ps1` compara a árvore atual com uma versão publicada: compila os dois lados
(sem o manifesto UAC) e compara o dry-run com a configuração, o `--init-config` e uma
compactação LZX real de dados de teste com relatório JSON. Não exige elevação e trabalha só em
uma pasta temporária.

```powershell
pwsh -File scripts/regression.ps1                    # contra a tag anterior ao HEAD
pwsh -File scripts/regression.ps1 -Baseline v0.1.3
```

### Fuzzing

Os parsers de dados externos são testados com `cargo-fuzz` (libFuzzer com AddressSanitizer) em
sete alvos: saída do `compact.exe` (`compact_output`), números com separador de milhar
(`localized_number`), resposta da API de releases (`release_json`), pacote ZIP do auto-updater
(`update_zip`), `compact-runner.toml` (`config_toml`), regras `[[folders]]` e exclusões
(`path_rules`) e sanitização de texto da TUI (`printable_text`). As invariantes ficam em
`src/fuzz_api.rs`, e as sementes versionadas em `fuzz/seeds/` também rodam no `cargo test`,
servindo de regressão para cada falha encontrada. No Windows, os alvos instalam um hook de panic
que encerra pelo `abort()` da CRT: assim o libFuzzer intercepta a falha e grava a entrada.

```powershell
# Pré-requisitos (uma vez): o nightly fixado em fuzz/rust-toolchain.toml e o cargo-fuzz
rustup toolchain install nightly-2026-12-10 --profile minimal --component rustfmt
cargo install cargo-fuzz --version 0.13.2 --locked

# Todos os alvos por 60 s cada (localiza o runtime do ASan do MSVC; não exige elevação)
.\scripts\fuzz.ps1
.\scripts\fuzz.ps1 -Seconds 600 -Target compact_output
```

Uma falha grava a entrada em `fuzz/artifacts/<alvo>/`; copiada para `fuzz/seeds/<alvo>/`, ela
passa a ser verificada pelo `cargo test`. O workflow `fuzz.yml` executa 5 minutos por alvo toda
semana e sob demanda.

## Uso via CLI

```powershell
# Abrir menu inicial + auto-updater + TUI
.\compact-runner.exe

# Pular o menu inicial e compactar todas as pastas configuradas diretamente
.\compact-runner.exe --run-all

# Pular o menu inicial e descompactar todas as pastas listadas em `excludes`
.\compact-runner.exe --uncompact-excluded

# Simular (listar todas as pastas e comandos exatos sem modificar arquivos)
.\compact-runner.exe --dry-run
.\compact-runner.exe --uncompact-excluded --dry-run

# Rodar apenas em discos específicos
.\compact-runner.exe --drives C,D

# Exportar o relatório final em texto ou JSON
.\compact-runner.exe --run-all --export relatorio.txt
.\compact-runner.exe --run-all --export relatorio.json

# Modo texto linear (sem TUI — ideal para automação ou Agendador de Tarefas)
.\compact-runner.exe --no-tui

# Desativar verificação de atualização nesta execução
.\compact-runner.exe --no-update

# Forçar recompactação (/F) ou usar CompactOS para C:\Windows
.\compact-runner.exe --force
.\compact-runner.exe --compact-os
```

## Atalhos na TUI (execução)

Durante a execução, a caixa de log de cada disco é removida da tela assim que a compactação
daquele disco termina; os discos restantes passam a ocupar o espaço liberado. O painel de status
continua exibindo todos os discos, e ao final da execução todas as caixas voltam a ficar
disponíveis para consulta (tecla `r`).

| Tecla | Ação |
| --- | --- |
| `1`–`9` / `Tab` / `Shift+Tab` / `←` `→` | Trocar a caixa de disco focada |
| `↑` / `↓` / `k` / `j` / `PgUp` / `PgDn` / `g` | Rolar o log da caixa focada (pausa follow e exibe contador `▾ N new`) |
| `f` / `G` / `End` | Retomar follow automático no fim do log |
| `z` | Zoom — maximiza/restaura a caixa focada em tela cheia |
| `r` | Alternar entre as Caixas de Log e o Relatório Final |
| `t` | Trocar tema de cores (`default`, `nord`, `gruvbox`, `dracula`, `mono`; respeita `NO_COLOR`) |
| `m` | Ligar/desligar captura de mouse (clique foca caixa, rodinha rola; desligue para selecionar texto) |
| `s` (após concluir) | Salvar relatório final em `compact-report-YYYYMMDD-HHMMSS.txt` |
| `?` | Abrir/fechar popup de ajuda com todos os atalhos |
| `Esc` | Fechar ajuda / sair do zoom / voltar do relatório (ou sair após concluir) |
| `q` / `Ctrl+C` | Cancelar com segurança encerrando todos os `compact.exe` filhos via Job Object (`2x` força saída) |
