<div align="center">
  <h1>compact-runner</h1>
  <p><strong>Compactação NTFS paralela por disco no Windows: executa o <code>compact.exe</code> pasta por pasta, com TUI ao vivo e relatório do espaço economizado.</strong></p>

  <p>
    <a href="https://github.com/Guilherme-Weber/compact-runner/releases/latest"><img src="https://img.shields.io/github/v/release/Guilherme-Weber/compact-runner?style=flat-square" alt="Última versão" /></a>
    <a href="https://github.com/Guilherme-Weber/compact-runner/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Guilherme-Weber/compact-runner/ci.yml?branch=main&style=flat-square&label=CI" alt="Status da CI" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/github/license/Guilherme-Weber/compact-runner?style=flat-square" alt="Licença MIT" /></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D4?style=flat-square" alt="Windows 10/11 x64" />
    <img src="https://img.shields.io/badge/rust-1.100%2B-orange?style=flat-square" alt="Rust 1.100+" />
  </p>

  <p>
    <a href="README.md">English</a> · <strong>Português (Brasil)</strong>
  </p>
</div>

<p align="center">
  <img src="docs/images/run.pt-BR.png" alt="Tela de execução do compact-runner: uma caixa de log ao vivo por disco (C: XPRESS4K; D:, E:, F: LZX) e o painel de status com progresso e espaço economizado por disco" width="100%" />
</p>

O `compact-runner` compacta discos inteiros com o `compact.exe` do próprio Windows (WOF: XPRESS4K, XPRESS8K, XPRESS16K, LZX) sem tocar nas pastas que o Windows precisa manter descompactadas. Mantém um `compact.exe` por disco em paralelo, mostra uma caixa de log ao vivo para cada disco e termina com um relatório do espaço economizado, exportável em texto ou JSON. A interface é em inglês ou em português do Brasil (segue o idioma de exibição do Windows; `language` na configuração ou `--language` escolhe um).

<details>
<summary><strong>Captura do menu inicial</strong></summary>

<p>O menu inicial mostra a configuração carregada e a verificação de atualização e oferece: compactar tudo, compactar uma pasta (colando o caminho; <code>Tab</code> troca o algoritmo), descompactar as pastas excluídas, criar um atalho no Menu Iniciar ou sair.</p>
<p><img src="docs/images/menu.pt-BR.png" alt="Menu inicial do compact-runner" width="100%" /></p>

</details>

## Por que o compact-runner

`compact /C /S` na raiz de um disco também compacta `C:\Windows`, os pacotes da Windows Store e outras pastas em que a compactação deixa o sistema mais lento ou quebra atualizações. Fazer isso à mão, pasta por pasta e disco por disco, leva horas e não gera nenhum resumo.

| Recurso | `compact-runner` | `compact.exe` à mão |
| --- | --- | --- |
| Disco inteiro com exclusões aninhadas (`Program Files\Windows Defender`) | Sim | Um comando por pasta |
| Algoritmo diferente por disco e por pasta (`[[folders]]`) | Sim | Um comando por pasta |
| Discos processados em paralelo | Sim, um `compact.exe` por disco | Um console por disco |
| Ignora junctions e symlinks (`skip_reparse_points`) | Sim | Manual |
| Não reenvia arquivos sem mudança que não comprimem (cache de arquivos) | Sim | Lê e tenta de novo a cada execução |
| Progresso ao vivo por disco e relatório final (texto/JSON) | Sim | Saída bruta no console |
| Descompactar exatamente o que a configuração exclui | Sim (`--uncompact-excluded`) | Manual |
| Automatizável (`--run-all --no-tui --export`) | Sim | Sim |

## Segurança e verificação

- **Processos filhos contidos:** todo `compact.exe` entra num Job Object com kill-on-close, então cancelar (`q`, `Ctrl+C`, fechar o console) ou uma falha do programa encerra os filhos. Se um filho em execução não conseguir entrar no Job Object, a TUI e a saída `--no-tui` mostram um aviso.
- **Processo elevado endurecido:** manifesto UAC `requireAdministrator`, `SetDefaultDllDirectories(SYSTEM32)`, `/DEPENDENTLOADFLAG:0x800`, CRT estático, `--remap-path-prefix` (sem caminhos locais no binário) e `compact.exe` iniciado pelo caminho absoluto do `System32`. O compilador nega código `unsafe` fora dos dois módulos adaptadores Win32.
- **Atualizações verificadas:** o auto-updater baixa por HTTPS (WinHTTP, TLS nativo), confere o digest SHA-256 publicado pelo GitHub e o cabeçalho PE, substitui só o `compact-runner.exe` e os arquivos de `terminal\` (nunca o seu `compact-runner.toml`) e desfaz a troca em caso de erro.
- **Testado:** 163 testes (21 deles de propriedade, com `proptest`), 7 alvos de `cargo-fuzz` para cada parser de dados externos (fuzzing semanal na CI), `cargo audit` diário que também falha em crates yanked ou sem manutenção, e um script de regressão que compara cada mudança com a última versão.
- **Tamanho:** um `compact-runner.exe` portátil de cerca de 5 MB e uma pasta opcional `terminal\` de 28 MB, sem dependências de runtime.

Detalhes em [docs/architecture.md](docs/architecture.md) e [docs/development.md](docs/development.md) (em inglês).

## Instalação

1. Baixe `compact-runner-<versão>-win64.zip` da [última versão](https://github.com/Guilherme-Weber/compact-runner/releases/latest).
2. Extraia numa pasta permanente (por exemplo `C:\Tools\compact-runner`). O ZIP traz o `compact-runner.exe`, o `compact-runner.toml` padrão, a pasta `terminal\` (um Windows Terminal enxuto, usado quando você abre o `.exe` com dois cliques), a licença, os READMEs e changelogs (inglês e português) e a política de segurança.
3. Revise o `compact-runner.toml` e execute o `compact-runner.exe`. O Windows pede permissão de administrador.

> [!NOTE]
> O `compact-runner.exe` não tem certificado Authenticode, então o SmartScreen pode avisar sobre editor desconhecido. Verifique o download antes:

<details>
<summary><strong>Verificar o hash SHA-256 e o atestado de build do GitHub</strong></summary>

```powershell
# Comparar com o arquivo .sha256 anexado à versão
(Get-FileHash compact-runner-<versão>-win64.zip -Algorithm SHA256).Hash

# Verificar a procedência do build no GitHub Actions (requer o GitHub CLI)
gh attestation verify compact-runner-<versão>-win64.zip -R Guilherme-Weber/compact-runner
```

</details>

## Requisitos

- Windows 10 ou 11 x64, volumes NTFS.
- Permissão de administrador (o executável a solicita; `--allow-non-admin` existe para testes).
- `compact.exe`, que já vem com o Windows.

## Uso

Ao abrir, o `compact-runner` verifica atualizações em segundo plano e mostra o menu inicial. `Enter` compacta todos os discos e pastas da configuração.

```powershell
.\compact-runner.exe                          # menu inicial + TUI
.\compact-runner.exe --dry-run                # lista pastas e comandos exatos, sem alterar nada
.\compact-runner.exe --run-all                # pula o menu e compacta tudo
.\compact-runner.exe --run-all --drives C,D   # só alguns discos
.\compact-runner.exe --uncompact-excluded     # descompacta as pastas listadas em excludes
.\compact-runner.exe --run-all --no-tui --export relatorio.json   # saída linear para o Agendador de Tarefas
```

| Opção | Efeito |
| --- | --- |
| `-c, --config <arquivo>` | Arquivo de configuração (padrão: `compact-runner.toml` ao lado do `.exe`) |
| `--init-config` | Grava a configuração padrão e sai |
| `-n, --dry-run` | Mostra o plano e os comandos do `compact.exe` sem executá-los |
| `-d, --drives C,D` | Executa só estes discos configurados |
| `--run-all` / `--uncompact-excluded` | Pula o menu: compacta tudo / descompacta as pastas excluídas |
| `--target-dir <pasta>` + `--algorithm` | Compacta só as subpastas de 1º nível de uma pasta |
| `-f, --force` | Passa `/F` para recompactar arquivos já compactados |
| `--rescan` | Ignora o cache de arquivos nesta execução: todos os arquivos vão de novo para o `compact.exe` |
| `--compact-os` | Usa `compact /CompactOS:always` para `C:\Windows` |
| `--no-tui` / `--no-update` | Saída linear / sem verificação de atualização |
| `--export <arquivo>` | Salva o relatório final (`.json` para JSON, outra extensão para texto) |
| `--language auto\|en-US\|pt-BR` | Idioma da interface nesta execução (vale mais que `language` na configuração) |

Teclas na TUI: `1`-`9`/`Tab` focam um disco, `↑`/`↓` rolam o log, `z` zoom, `r` relatório final, `t` tema, `m` mouse, `?` ajuda, `q` cancela com segurança (duas vezes força a saída). A lista completa está em [docs/pt-BR/configuration.md](docs/pt-BR/configuration.md#teclas-da-tui).

## Configuração

O `compact-runner.toml` fica ao lado do executável e é criado com padrões seguros na primeira execução. Cada entrada `[[drives]]` define o algoritmo e as exclusões de um disco; as regras `[[folders]]` trocam o algoritmo de uma pasta e de suas subpastas. Chaves desconhecidas são rejeitadas, então um erro de digitação nunca esvazia uma lista de exclusões em silêncio.

```toml
language = "pt-BR"   # ou "auto" (idioma do Windows) / "en-US"

[[drives]]
letter = "C"
algorithm = "XPRESS4K"
excludes = ["Windows", "Program Files\\WindowsApps"]

[[folders]]
path = "C:\\Games"
algorithm = "LZX"
```

Todas as chaves, as regras de exclusão e como regras `[[folders]]` aninhadas dividem uma pasta-pai estão em [docs/pt-BR/configuration.md](docs/pt-BR/configuration.md).

## Documentação

| Documento | Conteúdo |
| --- | --- |
| [docs/pt-BR/configuration.md](docs/pt-BR/configuration.md) | Esquema do `compact-runner.toml`, padrões, exclusões, regras `[[folders]]`, menu inicial e teclas da TUI |
| [docs/architecture.md](docs/architecture.md) | Planejamento, execução por disco, Job Object, sessão da TUI, auto-updater e modelo de segurança |
| [docs/adr/](docs/adr/README.md) | Registros de decisões de arquitetura: o motivo de cada escolha e quando reabrir (em inglês) |
| [GLOSSARY.md](GLOSSARY.md) | Termos usados no código e na documentação: drive plan, folder task, worker, log box... (em inglês) |
| [docs/development.md](docs/development.md) | Compilação, testes, fuzzing, script de regressão, regras de arquitetura, capturas e fluxo de release |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Como contribuir: preparação, checagens, regras de uma mudança, commits e PRs (em inglês) |
| [SECURITY.md](SECURITY.md) | Versões suportadas, escopo e reporte privado de vulnerabilidades |
| [CHANGELOG.pt-BR.md](CHANGELOG.pt-BR.md) | Histórico de versões |

## Compilação

O toolchain do Rust está fixado em [rust-toolchain.toml](rust-toolchain.toml).

```powershell
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
pwsh -File scripts/package.ps1     # compact-runner.exe + ZIP e .sha256 em dist\
```

Os testes de unidade rodam num terminal comum: o manifesto `requireAdministrator` vale só para o binário (`[[bin]] test = false`).

## Licença

O `compact-runner` é distribuído sob a [Licença MIT](LICENSE).
