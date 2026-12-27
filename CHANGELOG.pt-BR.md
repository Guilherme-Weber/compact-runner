# Changelog

[English](CHANGELOG.md) · **Português (Brasil)**

Todas as mudanças relevantes do projeto. Formato baseado em
[Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/); versões no
[Versionamento Semântico](https://semver.org/lang/pt-BR/).

## [Não lançado]

## [0.6.0] - 2026-12-27

### Adicionado

- A opção 5 do menu inicial cria um atalho do programa no Menu Iniciar do Windows.

## [0.5.2] - 2026-12-27

### Corrigido

- Descompactar as pastas excluídas (opção 3 do menu, `--uncompact-excluded`) pula um item de
  `excludes` feito de pontos, como `"."` ou `"Pasta\\.."`. O Windows abre a raiz do disco por ele, e o
  disco inteiro seria descompactado. O `scripts/uncompact-excluded.ps1` tem a mesma checagem.

## [0.5.1] - 2026-12-27

### Alterado

- O terminal atualizado só entra no lugar se tiver exatamente os arquivos que a versão nova espera.
  O atualizador recusa um pacote com arquivo do terminal repetido e tem limites menores para essa
  pasta.

### Corrigido

- Um erro ao desenhar um quadro não deixa mais metade dele para sair junto com o seguinte, e a saída
  do programa sempre encerra uma atualização de tela que ficou aberta.
- Cache de arquivos: um cache que uma versão mais nova converte enquanto esta espera por ele é
  recusado, em vez de usado com o layout errado.

## [0.5.0] - 2026-12-25

### Adicionado

- O relatório final lista os erros por motivo, com os primeiros arquivos de cada um (até 200 por
  pasta e motivo no JSON, 15 por motivo no texto).

### Corrigido

- Cache de arquivos: um arquivo aberto para escrita em outro programa fazia o lote inteiro perder o resultado "já compactado", e
  esses arquivos iam de novo ao `compact.exe` a cada execução. Agora só os arquivos com o nome que
  falhou são tentados de novo.

## [0.4.1] - 2026-12-25

### Corrigido

- Descompactar as pastas excluídas (opção `[3]`) podia sair da unidade quando um item de `excludes`
  tinha a letra de outra unidade depois de uma barra invertida (`\D:\Foo` no `C:`). Agora esses itens
  são ignorados.

## [0.4.0] - 2026-12-25

### Adicionado

- **Terminal portátil:** o ZIP agora traz um Windows Terminal enxuto e travado em `terminal\`. Com
  dois cliques, o `compact-runner.exe` abre o menu inicial nele, e não no console clássico.
  Execuções iniciadas com uma ação direta mantêm o console e o código de saída. **Vindo da 0.3.2 ou
  anterior, extraia o ZIP uma vez:** o atualizador dessas versões troca só o `.exe`.
- Progresso da execução inteira no botão da barra de tarefas.
- Tema `light`, para terminais de fundo claro.

### Alterado

- **Visual novo:** barras de progresso em degradê que crescem com a janela, linha do menu
  destacada, bordas mais discretas e linhas de log em que o nome do arquivo se destaca dos números.
- **Cache de arquivos:** o caminho de cada pasta é gravado uma vez só. Um cache de 3,6 milhões de
  arquivos caiu de 632 MB para 221 MB, e conferir 40.000 arquivos sem mudança leva metade do tempo e
  da memória. O cache existente é convertido uma vez, na primeira execução (17 s para esse).
  Versões anteriores não leem o formato novo.
- A tela é desenhada no máximo 30 vezes por segundo, cada quadro numa única escrita, e os eventos de
  um disco são agrupados: uma pasta com muitos arquivos pequenos não redesenha mais a tela a cada um.
- O log mostra o cabeçalho de uma pasta uma vez, e não uma vez por arquivo.

### Corrigido

- A mensagem depois de salvar um relatório e o estado `on`/`off` do mouse não eram traduzidos.

## [0.3.2] - 2026-12-20

### Corrigido

- Cache de arquivos: um arquivo com caminho de mais de 259 caracteres fazia o `compact.exe`
  responder `Out of memory.` e parar, então o resto daquele lote não era compactado e a pasta
  falhava. Agora esses arquivos ficam fora das listas, com um aviso no log da unidade (antes da
  0.3.0, o `compact /S` os pulava sem avisar).
- Uma pasta com falha mostrava `compact.exe returned code Some(1)`; agora mostra `code 1`.
- A caixa de log de uma unidade mostrava só o algoritmo da unidade, então uma pasta compactada em
  `LZX` por uma regra `[[folders]]` parecia `XPRESS4K` no `C:`. O título agora acrescenta o
  algoritmo da pasta quando ele é diferente (`C: XPRESS4K [RUN] · Games · LZX`).

## [0.3.1] - 2026-12-20

### Corrigido

- Cache de arquivos: quando o algoritmo de uma pasta mudava (uma regra `[[folders]]` nova, por
  exemplo), os arquivos já compactados com o algoritmo antigo iam para o `compact.exe` sem `/F`;
  ele os pulava e o cache gravava o algoritmo novo mesmo assim. Agora eles vão com `/F` e são
  recompactados. Arquivos gravados errado pela 0.3.0 precisam de uma execução com `--force` (o
  `--rescan` não resolve: também roda sem `/F`).
- O dry run não diz mais que o cache de arquivos está ligado com `--force` e
  `--uncompact-excluded`, que rodam `compact /S` em pastas inteiras.

### Alterado

- A configuração padrão não tem mais regras `[[folders]]`: as três pastas que ela listava eram
  de um computador específico e passam a usar o algoritmo do `C:` (`XPRESS4K`). Um
  `compact-runner.toml` que já existe não muda; para manter o `LZX` nelas, acrescente as regras nele.

## [0.3.0] - 2026-12-19

### Adicionado

- Cache de arquivos: o `compact-runner.cache.sqlite`, ao lado do `.exe`, registra o que o
  `compact.exe` fez com cada arquivo. A execução seguinte envia só os arquivos novos ou
  alterados, então os que não comprimem (áudio, vídeo, imagens, caches criptografados) deixam
  de ser lidos e testados de novo a cada execução. Numa amostra de 1 GB de áudio, imagens, vídeo e
  um cache criptografado (218 arquivos), uma execução sem nada novo caiu de 4,33 s para 0,04 s.
  `file_cache = false` desliga o cache; `--rescan` ignora o cache numa execução. O relatório
  conta os arquivos sem mudança (linha `Cache:`, `files_unchanged` no JSON). ADR 0007.
- `GLOSSARY.md`: os termos usados no código e na documentação (drive plan, folder task, worker,
  log box, measured change...), com link nos READMEs e no `CONTRIBUTING.md`.
- O guia de configuração e controles também está em português
  ([docs/pt-BR/configuration.md](docs/pt-BR/configuration.md)), com link no `README.pt-BR.md`.

### Alterado

- Uma unidade indisponível (`OFF`) não ganha mais caixa de log na grade, nem durante nem depois
  da execução; o painel de status e o relatório continuam mostrando a unidade. As caixas das
  unidades disponíveis ficam com o espaço.

### Corrigido

- A interface em português traduz o lado direito do título da caixa de cada unidade:
  `PAUSED ▾ N new`, `PAUSED` e `FOLLOW` aparecem como `PAUSADO ▾ N novas`, `PAUSADO` e
  `SEGUINDO`.
- O guia de configuração agora lista todas as teclas que o programa aceita: `h` / `l` para trocar
  a unidade em foco, `Home` / `g` para ir ao início de um log, `Enter` para sair depois da
  execução e as teclas de navegação, tema e campo de pasta do menu inicial.

## [0.2.0] - 2026-12-11

### Adicionado

- Interface em inglês (padrão) ou português do Brasil: chave `language` no `compact-runner.toml`
  (`"auto"`, `"en-US"`, `"pt-BR"`) e opção `--language`. Em `auto` segue o idioma de exibição do
  Windows (português → pt-BR, qualquer outro → inglês). Vale para menu, TUI, saída `--no-tui`,
  dry-run, relatório em texto e mensagens de erro.
- Testes que falham quando um texto marcado fica sem tradução pt-BR, quando uma tradução deixa de
  ser usada ou quando os marcadores `{0}` diferem entre os idiomas.
- Capturas `docs/images/*.pt-BR.png` para o `README.pt-BR.md`.
- Hook `.githooks/pre-commit` versionado (ativar com `git config core.hooksPath .githooks`):
  recusa arquivos de texto preparados com caracteres de controle, a mesma checagem da CI.
- Resumo de cobertura de testes na CI (`cargo llvm-cov`, no resumo do job; sem meta fixa).
- A `main` só aceita mudanças por pull request com a CI verde (ruleset do repositório); os passos
  de release em `docs/development.md` dizem isso.
- Registros de decisões de arquitetura em `docs/adr/` (em inglês) para as principais escolhas já
  feitas (um worker por disco, Job Object, caminho do System32, configuração estrita, `jiff`,
  chaves de tradução).
- Cooldown de dependências: `cargo update` e `cargo add` ignoram versões publicadas há menos de
  7 dias (`global-min-publish-age` em `.cargo/config.toml`).
- `CONTRIBUTING.md` (em inglês): preparação, checagens antes do commit, regras de uma mudança,
  commits e pull requests.
- Testes de propriedade (`proptest`) para chaves de caminho e regras de pasta, números
  localizados, versões, limpeza de texto, marcadores e a janela do campo de pasta do menu.

### Alterado

- Comentários do `compact-runner.toml` padrão e ajuda da linha de comando (`--help`) em inglês.
- Uma configuração com `language` não é lida por versões até a 0.1.5 (chave desconhecida).
- Comentários do código, workflows, scripts, `clippy.toml` e `SECURITY.md` em inglês. As notas
  da release geradas pelo `scripts/package.ps1` (instalação e verificação) também.
- Changelog em inglês (`CHANGELOG.md`) com versão em português (`CHANGELOG.pt-BR.md`, também no
  ZIP); as notas da release vêm da versão em inglês e apontam para a em português.

### Corrigido

- O aviso de falta de privilégio de administrador segue o idioma escolhido (ficava em português).
- Um espaço no fim do nome de uma pasta num caminho da configuração (`C:\Apps \Foo`) não
  impede mais a regra ou a exclusão de casar com a pasta real; o Windows descarta esses espaços.
  Achado pelos novos testes de propriedade.

## [0.1.5] - 2026-12-10

### Adicionado

- `scripts/regression.ps1`: análise de regressão contra uma versão publicada (dry-run com a
  configuração, `--init-config` e compactação LZX real com relatório JSON, comparados lado a lado).
- Aviso na TUI e no modo `--no-tui` quando um `compact.exe` em execução não entra no Job Object
  (ele sobreviveria a um encerramento abrupto do compact-runner).
- README em inglês (`README.md`) com versão em português (`README.pt-BR.md`), capturas da TUI e
  documentação em `docs/` (configuração, arquitetura e desenvolvimento).
- `scripts/screenshots.ps1`: gera `docs/images/run.png` e `menu.png` a partir dos dados fixos
  dos testes da interface (navegador headless em 2x DPI).

### Alterado

- Regras de arquitetura viram verificação: `#![deny(unsafe_code)]` com exceção só em `platform`
  e no novo módulo `winhttp` (transporte do auto-updater), e `clippy.toml` com
  `disallowed-methods` para processos filhos, terminal, panic hook, `process::exit`,
  `thread::sleep` e `LoadLibrary*`.
- `cargo audit` falha também em avisos (`.cargo/audit.toml`), audita o `fuzz/Cargo.lock` e roda
  todo dia no CI, além de a cada push.
- `scripts/package.ps1` exige PowerShell 7 (`#Requires`), e o toolchain do fuzz inclui `rustfmt`.
- O ZIP da release inclui também o `README.pt-BR.md`.
- `siphasher` 1.0.4 → 1.0.5 (patch).
- SHA-256 em hex num único `sha256_hex`, com teste de vetores conhecidos (FIPS 180-2).
- Teste de cancelamento do runner guiado por evento, sem `sleep`.

### Removido

- Clone sem uso (`shown`) no planejador de `[[folders]]`.

### Segurança

- `compact.exe` é iniciado pelo caminho absoluto do diretório do sistema (`GetSystemDirectoryW`).
  Com o nome sem caminho, o Windows procurava antes na pasta do `compact-runner.exe`, e um
  `compact.exe` colocado ao lado dele rodaria como administrador.

## [0.1.4] - 2026-12-10

### Alterado

- `chrono` (sem mantenedor, RUSTSEC-2026-0543) substituído por `jiff` 1.x. O relatório JSON
  exportado mantém as datas em RFC 3339 com offset (ex. `2026-11-28T10:00:00-03:00`), sem a
  anotação de fuso.
- Dependências atualizadas para as versões mais recentes: `windows` 0.101, `toml` 1.x,
  `sha2` 0.11, `serde_json` 1.0.157 e demais atualizações compatíveis.
- Toolchain Rust 1.100.1 e nightly do fuzz `nightly-2026-12-10`.
- CI: `cargo-audit` 0.23.0, `taiki-e/install-action` 2.90.18 e job de publicação em
  `ubuntu-26.04`.

### Segurança

- `serde_json` 1.0.157 corrige RUSTSEC-2026-0649, RUSTSEC-2026-0650 (estouro de pilha ao ler
  JSON não confiável, como o da API de releases usada pelo auto-updater) e RUSTSEC-2026-0659.
- `cargo audit` sem nenhum aviso permitido.

## [0.1.3] - 2026-12-03

### Adicionado

- Ampliação da suíte de testes unitários (de 71 para 86 testes), cobrindo matriz de lançamento
  da CLI, `CompactOs`, reparse points, pastas inacessíveis, configurações apenas com
  `[[folders]]`, `--uncompact-excluded`, motor de streams do `runner` (cancelamento, `/I`,
  loteamento e stderr), redirecionamento/cabeçalhos e troca atômica/rollback no auto-updater.

### Alterado

- Sessão única de terminal (`TerminalSession`) com tema passado explicitamente às telas,
  evitando flicker entre o menu inicial e a execução.
- Menu inicial reorganizado em `tui/menu/{mod,state,render}.rs` com estado encapsulado
  (`PathInput` com cache de existência) e renderização 100% pura (sem `is_dir()` por frame).
- Planejador unificado em `discovery::plan_run` com *seam* interno de leitura (`FsView`/`MemFs`)
  compartilhado por testes unitários e pelo alvo de fuzz `path_rules`.
- Coordenador `ActiveRun` compartilhado entre modo TUI e `--no-tui`, e motor de streams separado
  do spawn de `compact.exe` no `runner`.
- Adaptadores Win32 consolidados em `platform.rs` (substituindo `elevation.rs` e `disk_info.rs`),
  `printable` movido para `report.rs`, parsing/resolução de modos concentrados em `cli.rs` e
  validador único de `update_repo`.

### Corrigido

- Tema escolhido com `t` no menu inicial agora é preservado ao iniciar a compactação na TUI.
- Configurações apenas com `[[folders]]` (ou com regras `[[folders]]` em unidades fora de
  `[[drives]]`) agora montam planos corretamente em vez de falhar com plano vazio.
- `--uncompact-excluded` passa a usar a mesma normalização de `excludes` do planejador,
  ignorando caminhos de outras unidades.
- Modo `--no-tui` agora responde a `CTRL_BREAK_EVENT` e `CTRL_CLOSE_EVENT` cancelando os
  processos `compact.exe` filhos.
- Execuções canceladas passam a reportar os diretórios já visitados (`live_dirs_visited`) em
  vez de `0`.

## [0.1.2] - 2026-11-28

### Adicionado

- Fuzzing com `cargo-fuzz` (libFuzzer + AddressSanitizer) em sete alvos: saída do `compact.exe`,
  números localizados, JSON da API de releases, ZIP do auto-updater, `compact-runner.toml`, regras
  `[[folders]]` e exclusões, e sanitização de texto da TUI. Script `scripts/fuzz.ps1`, workflow
  semanal `fuzz.yml` e sementes em `fuzz/seeds/` verificadas também pelo `cargo test`.
- Avisos no dry-run, no modo texto e no log do disco para regras `[[folders]]` que não foram
  aplicadas (pasta inexistente, excluída, dentro de junction ou inacessível).
- Validação da configuração: caminho absoluto com letra de unidade e sem duplicatas em
  `[[folders]]`, e `update_repo` no formato `dono/repositorio`.
- `dependabot.yml` para as actions e ambiente `release` (só tags `v*`) no job que publica a release.
- Testes do relatório final (texto e JSON), da montagem dos planos pela linha de comando e do menu.

### Alterado

- `compact-runner.toml` padrão: três pastas do `C:` compactadas em LZX por regras `[[folders]]`
  (saíram das exclusões do `C:`); o restante do `C:` segue em XPRESS4K.
- Regras `[[folders]]` valem também para as subpastas, e a mais específica vence (antes só o
  caminho exato casava, e a opção `[2]` usava o algoritmo do disco numa subpasta de uma pasta LZX).
- Uma regra dentro de outra pasta do plano divide a pasta-pai: os arquivos soltos dela viram uma
  tarefa sem `/S` e cada subpasta é planejada separadamente. Antes a regra entrava no fim da fila e
  não fazia efeito, porque a pasta-pai já tinha compactado tudo com o algoritmo dela.
- Chaves desconhecidas no `compact-runner.toml` são rejeitadas com erro. Antes um erro de digitação
  como `exludes` era ignorado e deixava as exclusões vazias, colocando `C:\Windows` na fila.
- Falha de integridade ou de instalação na atualização aparece no cabeçalho do menu como
  "atualização falhou", em vez de "offline / sem release".

### Corrigido

- Linha de taxa de compressão com número gigante não vira mais taxa infinita (`inf`) no relatório.
- Extração do executável no auto-updater limita a memória reservada e lida a 64 MiB, em vez de
  confiar no tamanho declarado no cabeçalho do ZIP (o fuzz achou uma alocação de 4 GB).
- Variação do espaço livre no relatório é calculada sem estouro no cast `u64 -> i64`.
- Falhas por panic nos alvos de fuzz passam a gravar a entrada em `fuzz/artifacts/` no Windows.

## [0.1.1] - 2026-11-28

### Alterado

- A caixa de log de um disco sai da grade da TUI assim que a compactação dele termina (concluída
  ou cancelada), e os discos que ainda estão rodando ocupam o espaço liberado. O foco passa para a
  próxima caixa ativa, e o painel de status continua listando todos os discos. Ao fim da run,
  todas as caixas voltam a aparecer para consulta dos logs (tecla `r`).

## [0.1.0] - 2026-11-28

### Adicionado

- Execução paralela de `compact.exe` pasta por pasta em modo Administrador com 1 worker ativo por
  disco (`C:`, `D:`, `E:`, `F:`) e encerramento seguro de processos filhos via Windows Job Object.
- Configuração portátil `compact-runner.toml` carregada/gerada automaticamente na pasta do
  executável, com regras por disco, regras por pasta (`[[folders]]`), exclusões de 1º nível e
  exclusões aninhadas (expansão automática em torno de pastas excluídas do Windows em
  `Program Files`, `Program Files (x86)` e `ProgramData`).
- Menu inicial interativo na TUI:
  - `[1]` compactar todas as pastas configuradas (padrão com `Enter`);
  - `[2]` compactar pasta específica com suporte a colar caminho (`Ctrl+V`, `Win+V`, `Shift+Ins`,
    botão direito), detecção automática do algoritmo do disco e rolagem horizontal do campo;
  - `[3]` descompactar (`compact /U /S /A /I /EXE`) todas as pastas excluídas seguindo a
    configuração (`--uncompact-excluded`);
  - `[4]` sair.
- Interface TUI com 1 caixa de log ao vivo por disco em execução, painel de status da run abaixo,
  contador incremental em segundo plano de subpastas restantes (`visitadas/total · faltam N`),
  5 temas de cor (tecla `t`, com suporte a `NO_COLOR`), zoom (`z`), mouse (`m`), ajuda (`?`) e
  relatório final exportável em texto ou JSON.
- Atualização automática via GitHub Releases usando WinHTTP (TLS nativo do Windows), verificação
  obrigatória de SHA-256 e cabeçalho PE (`MZ`), troca atômica preservando `compact-runner.toml`.
- Script auxiliar `scripts/uncompact-excluded.ps1` para descompressão alinhada ao
  `compact-runner.toml` (com suporte a `-DryRun`).
- Hardening para processo elevado: manifesto UAC `requireAdministrator`,
  `/DEPENDENTLOADFLAG:0x800`, `SetDefaultDllDirectories(SYSTEM32)`, CRT estático (`+crt-static`)
  e build determinístico sem vazamento de caminhos locais.
