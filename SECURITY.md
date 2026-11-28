# Política de segurança

O `compact-runner` executa `compact.exe` como administrador no Windows (manifesto UAC
`requireAdministrator`). Falhas que permitam escalonamento indevido de privilégios, carregamento
indevido de DLLs, adulteração da atualização automática ou execução fora do escopo configurado são
tratadas com prioridade.

## Versões suportadas

Somente a versão mais recente publicada em
[releases](https://github.com/Guilherme-Weber/compact-runner/releases) recebe correções.

## Como reportar

Não abra uma issue pública. Use o reporte privado do GitHub: aba **Security** do repositório,
botão **Report a vulnerability**. Inclua a versão (`compact-runner --version`), a versão do
Windows, os passos para reproduzir e o impacto observado.

O recebimento é confirmado em até 7 dias. A correção é publicada numa nova versão, com crédito a
quem reportou, se desejado, depois que a correção estiver disponível.

## Escopo

- O executável `compact-runner.exe`, o mecanismo de atualização automática (`src/update.rs`) e os
  scripts em `scripts/`.
- Fora do escopo: comportamento interno do `compact.exe` ou do sistema de arquivos NTFS do Windows,
  e ações que já exigem privilégios de administrador.
