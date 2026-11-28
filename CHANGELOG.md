# Changelog

Todas as mudanças relevantes do projeto. Formato baseado em
[Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/); versões no
[Versionamento Semântico](https://semver.org/lang/pt-BR/).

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

- `compact-runner.toml` padrão: `C:\Modding`, `C:\Programs` e `C:\SteamGames` compactadas em LZX
  por regras `[[folders]]` (saíram das exclusões do `C:`); o restante do `C:` segue em XPRESS4K.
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
