# Configuração

[English](../configuration.md) · **Português (Brasil)**

O `compact-runner` lê o `compact-runner.toml` da pasta do `compact-runner.exe` (ou o arquivo indicado com `--config`). Se o arquivo não existir, ele é criado com os padrões descritos abaixo; `--init-config` grava o arquivo de novo e sai.

## Validação

O arquivo é conferido antes de qualquer execução:

- Chaves desconhecidas param o programa com erro. Um erro de digitação como `exludes` não consegue esvaziar uma lista de exclusões sem aviso e mandar o `C:\Windows` para a fila.
- Os caminhos de `[[folders]]` precisam ser absolutos, com letra de unidade, e o mesmo caminho não pode aparecer duas vezes.
- `update_repo` precisa ter o formato `dono/repositório`.

## Chaves de primeiro nível

| Chave | Padrão | Significado |
| --- | --- | --- |
| `language` | `"auto"` | Idioma da interface: `auto` segue o idioma de exibição do Windows (português dá `pt-BR`, qualquer outro `en-US`); `"en-US"` ou `"pt-BR"` fixa o idioma. `--language` vale no lugar dela em uma execução |
| `auto_update` | `true` | Procura a última GitHub Release ao iniciar (em segundo plano, limite de 5 s) |
| `update_repo` | `"Guilherme-Weber/compact-runner"` | Repositório usado pelo atualizador automático |
| `default_single_folder_algorithm` | `"LZX"` | Algoritmo de uma pasta escolhida no menu quando a unidade dela não tem entrada em `[[drives]]` |
| `global_excludes` | `$Recycle.Bin`, `System Volume Information`, `Recovery`, `Config.Msi`, `MSOCache` | Pastas puladas em todas as unidades (sem diferenciar maiúsculas e minúsculas) |
| `skip_reparse_points` | `true` | Pula links simbólicos e junções NTFS (por exemplo `C:\Documents and Settings`) |
| `file_cache` | `true` | Lembra quais arquivos o `compact.exe` já tratou e envia só os novos ou alterados ([Cache de arquivos](#cache-de-arquivos)) |
| `use_compact_os_for_windows` | `false` | Usa `compact /CompactOS:always` no `C:\Windows` (o mesmo que `--compact-os`) |

Algoritmos: `XPRESS4K`, `XPRESS8K`, `XPRESS16K`, `LZX`. O XPRESS4K é o mais rápido para ler de volta; o LZX economiza mais espaço e combina com pastas mais lidas do que gravadas (jogos, programas instalados, arquivos guardados).

## `[[drives]]`

Uma entrada por unidade a compactar.

```toml
[[drives]]
letter = "D"
algorithm = "LZX"
excludes = ["WindowsApps", "Program Files\\ModifiableWindowsApps"]
```

| Chave | Significado |
| --- | --- |
| `letter` | Letra da unidade (`"C"` ou `"C:"`) |
| `algorithm` | Algoritmo de todas as pastas da unidade que não estão numa regra `[[folders]]` |
| `excludes` | Pastas a pular, relativas à raiz da unidade |

Cada pasta de primeiro nível da unidade vira uma tarefa: `compact /C /S /A /I /EXE:<algoritmo>` executado dentro dessa pasta.

### Exclusões

Uma exclusão pode ser um nome de primeiro nível (`"Windows"`) ou um caminho aninhado relativo à unidade (`"Program Files\\Windows Defender"`). Quando uma pasta contém subpastas excluídas, o `compact-runner` a divide: os arquivos soltos da pasta viram uma tarefa sem `/S`, e cada subpasta não excluída vira uma tarefa própria. É assim que a configuração padrão compacta os programas de terceiros em `C:\Program Files` sem tocar nos componentes do Windows que ficam ali.

As exclusões sempre vencem as regras `[[folders]]`.

## `[[folders]]`

Uma regra define o algoritmo de uma pasta e de todas as subpastas dela. Com regras aninhadas, vale a mais específica.

```toml
[[folders]]
path = "C:\\Games"
algorithm = "LZX"
```

Uma regra dentro de uma pasta que já está no plano divide essa pasta-pai, do mesmo jeito que uma exclusão, para que a regra interna não seja sobrescrita nem ignorada. Uma regra também pode apontar para uma unidade sem entrada em `[[drives]]`; nesse caso, só aquela pasta é compactada nessa unidade.

Regras de pastas que não existem, que estão excluídas ou que ficam dentro de uma junção geram um aviso no dry run e no log da unidade.

## Configuração padrão

| Unidade ou pasta | Algoritmo | Pulado |
| --- | --- | --- |
| `C:` | XPRESS4K | `Windows`, `PerfLogs`, `OneDriveTemp`, `TEMP` e as subpastas do Windows em `Program Files`, `Program Files (x86)` e `ProgramData` |
| `D:` | LZX | `WindowsApps`, `Program Files\ModifiableWindowsApps` |
| `E:`, `F:` | LZX | |

Não há regras `[[folders]]` por padrão. Unidades que não existem no computador aparecem como indisponíveis e são puladas. Rode `compact-runner.exe --dry-run` para ver o plano e os comandos exatos no seu computador.

## Cache de arquivos

Sem `/F`, o `compact.exe` pula arquivos que já estão compactados. Mas um arquivo que não comprime (áudio, vídeo, imagens, arquivos compactados, caches criptografados) continua sem compressão, e toda execução lê esse arquivo e tenta de novo.

O `compact-runner.cache.sqlite`, ao lado do `.exe`, registra cada arquivo que o `compact.exe` já tratou: tamanho, data de modificação, algoritmo e resultado. Na execução seguinte:

- Um arquivo com o mesmo tamanho, a mesma data e o mesmo algoritmo não é enviado de novo. A compressão WOF não muda a data de modificação.
- Só os arquivos novos ou alterados vão para o `compact.exe`, com o caminho de cada um, em lotes. Cada unidade continua com um `compact.exe` por vez.
- Um arquivo cujo caminho completo passa de 259 caracteres fica de fora, com um aviso no log da unidade: o `compact.exe` não aceita esse caminho (responde `Out of memory.` e para). Sem o cache, o `compact /S` pula o arquivo sem avisar.
- Um arquivo compactado com outro algoritmo (a regra da pasta mudou) vai com `/F`. Sem `/F`, o `compact.exe` pula um arquivo que já está compactado, seja qual for o algoritmo.
- Arquivos apagados saem do cache.

Um cache gravado pela 0.3.2 ou anterior é convertido para um formato menor na primeira execução. Essas versões não leem o formato novo: avisam e rodam sem o cache.

O log da unidade mostra quantos arquivos foram pulados. O relatório final ganha a linha `Cache:`, e o relatório JSON traz `files_unchanged`.

| Para | Faça |
| --- | --- |
| Enviar todos os arquivos de novo uma vez (o cache é regravado) | `--rescan` |
| Desligar o cache | `file_cache = false` |
| Começar do zero | Apague o `compact-runner.cache.sqlite` |

`--force` (`/F`) e a opção `[3]` (`/U`) continuam rodando `compact /S` na pasta inteira e depois tiram essa pasta do cache. O cache não percebe um arquivo cuja compressão outra ferramenta mudou sem gravar nele: nesse caso, use `--rescan`. Com o cache ligado, as subpastas que são junctions também seguem o `skip_reparse_points`; antes, o `compact /S` entrava nelas. A decisão está registrada no [ADR 0007](../adr/0007-file-cache.md) (em inglês).

## Desfazer a compactação das pastas excluídas

`compact-runner.exe --uncompact-excluded` (opção 3 do menu) executa `compact /U /S /A /I /EXE` em cada pasta listada em `excludes`, um processo por unidade, com as mesmas caixas de log de uma execução normal. Serve para deixar um disco de acordo com a configuração depois que uma pasta foi compactada por engano ou por outra ferramenta. O `scripts/uncompact-excluded.ps1` faz o mesmo pelo PowerShell (`-DryRun` para ver antes). Um item com `.` ou `..` no caminho é pulado, porque o Windows abriria por ele a raiz do disco ou outra pasta.

## Menu inicial

Aberto com dois cliques, o programa mostra o menu no Windows Terminal que vem em `terminal\`. Apague essa pasta para continuar no console clássico. A janela não tem abas, shells nem configurações, porque roda como administrador; o `settings\settings.json` dela é regravado a cada início, então edições nele não duram. Para selecionar texto com o mouse ligado (`m`), segure `Shift`.

| Opção | Ação |
| --- | --- |
| `[1]` (padrão, `Enter`) | Compacta todas as unidades e pastas da configuração |
| `[2]` | Compacta uma pasta: cole o caminho (`Ctrl+V`, `Win+V`, botão direito, `Shift+Ins`; as aspas do "Copiar como caminho" do Explorer são removidas). O algoritmo vem da unidade da pasta; `Tab` percorre os quatro algoritmos |
| `[3]` | Descompacta as pastas excluídas (o mesmo que `--uncompact-excluded`) |
| `[4]` | Sair |
| `[5]` | Cria um atalho no Menu Iniciar, para a busca do Windows achar o programa. Ele fica na conta que aceitou o aviso do UAC; escolha a opção de novo depois de mudar o programa de pasta, ou apague o atalho para removê-lo |

`↑` / `↓` (ou `k` / `j`) e `Enter` escolhem uma opção, ou aperte o número dela; `t` troca o tema e `q` / `Esc` saem. No campo da pasta, `Ctrl+U` limpa o caminho e `Esc` volta ao menu.

Quando a verificação de atualização encontra uma versão nova, o menu pergunta se deve instalar e reiniciar (`s` ou `y` aceitam; `n`, `Esc` ou `Enter` recusam).

## Teclas da TUI

O título da caixa de log mostra o algoritmo da unidade e a pasta em andamento; quando uma regra `[[folders]]` dá outro algoritmo a essa pasta, o título o acrescenta (`C: XPRESS4K RUN · Games · LZX`). A caixa de log de uma unidade sai da tela quando aquela unidade termina, e as que continuam ocupam o espaço. Uma unidade indisponível (`OFF`) nunca ganha caixa. O painel de status mantém todas as unidades, inclusive as `OFF`. No fim da execução, voltam as caixas de todas as unidades disponíveis (`r`).

| Tecla | Ação |
| --- | --- |
| `1`-`9` / `Tab` / `Shift+Tab` / `←` `→` / `h` `l` | Foca outra caixa de unidade |
| `↑` / `↓` / `k` / `j` / `PgUp` / `PgDn` | Rola o log em foco (pausa o acompanhamento e mostra `PAUSADO ▾ N novas`) |
| `Home` / `g` | Vai para o início do log em foco |
| `f` / `G` / `End` | Volta a acompanhar o fim do log |
| `z` | Amplia a caixa em foco para a tela inteira e volta |
| `r` | Alterna entre as caixas de log e o relatório final |
| `t` | Troca o tema (`default`, `nord`, `gruvbox`, `dracula`, `light`, `mono`); `NO_COLOR` força o `mono` |
| `m` | Liga e desliga a captura do mouse (clique foca, roda rola; desligue para selecionar texto) |
| `s` (depois da execução) | Salva o relatório em `compact-report-AAAAMMDD-HHMMSS.txt` |
| `?` | Janela de ajuda |
| `Esc` | Fecha a ajuda, sai do zoom, sai do relatório ou sai do programa depois da execução |
| `Enter` (depois da execução) | Sai do programa |
| `q` / `Ctrl+C` | Cancela: todos os `compact.exe` filhos são encerrados pelo Job Object (aperte duas vezes para forçar a saída) |

## Relatórios

No fim de uma execução, o relatório final lista, por unidade e por pasta, os arquivos processados, o espaço economizado informado pelo `compact.exe`, a variação de espaço livre medida no volume, os erros e a duração. `--export <arquivo>` grava o relatório em JSON quando a extensão é `.json` e em texto nos outros casos. Os horários no JSON seguem o RFC 3339 com o fuso local (`2026-12-10T14:03:11-03:00`).
