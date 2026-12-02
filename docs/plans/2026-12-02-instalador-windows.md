# Instalador próprio do rpv para Windows

Um `rpv-setup.exe` com a janela aprovada no mock (`.preview/instalador/mock.html`): boas-vindas com o disco, seletor de idioma e "Player padrão", instalando, pronto, erro. Por baixo roda o setup do Inno em silêncio.

## Para decidir (efeito prático)

- "Player padrão" ligado: no fim a página do rpv nas Configurações do Windows abre. No Windows 11 ela pede um clique por tipo de vídeo. Só navegador ganha o botão único (ghacks, 29/11/2026). O Windows também pergunta sozinho na primeira vez que cada tipo é aberto.
- O Wine não prova o player padrão, os cantos, a fluidez, a escala nem o SmartScreen.

## Base

`main` em `9c63ba6`. O `rpv.exe` embutido é o mesmo do zip do release v2026.12.2. Confira o SHA-256 antes de empacotar. Sem push. Só o anexo ao release privado foi autorizado.

## Contratos

- Crate `crates/rpv-setup` (bin `rpv-setup`). Dependências: `rpv-text`, `rpv-still` e `windows-sys = "0.61.2"`, esta só no alvo Windows. Nenhuma entrada nova no `Cargo.lock` além do próprio crate.
- `RPV_SETUP_PAYLOAD=<setup do Inno>` no build. Sem ele, o payload fica vazio e a instalação cai no estado de erro.
- Setup do Inno (`packaging/windows/rpv.iss`): `Software\rpv\Capabilities` mais `FileAssociations`, e `Software\RegisteredApplications\rpv` em HKCU. O evento `CurInstallProgressChanged` manda `PostMessage(hwnd, WM_APP+1, cur, max)` para o `/RPVHWND=`.
- Linha de comando: `rpv-inno.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /LANG=<pt|en|ja|zh> /RPVHWND=<n> /LOG=<%TEMP%\rpv-setup.log>`. Extraia para uma pasta nova e privada em `%TEMP%` e apague-a no fim.
- Saída 0 vai para "pronto". Qualquer outro código vai para "erro", e "Tentar de novo" roda outra vez.
- `rpv.conf` (`%APPDATA%\rpv`): troque a última linha `ui-lang=` ou acrescente uma. As outras linhas não mudam. Grave num temporário e depois renomeie.
- Player padrão: `ShellExecuteW("ms-settings:defaultapps?registeredAppUser=rpv")`. Se falhar, "pronto" continua sendo "pronto".
- X durante a instalação esconde a janela e deixa o setup terminar.
- Dump de quadros: `rpv-setup --frames <pasta> [--scale s]` grava os estados do mock em PAM, em qualquer sistema.
- Build: `packaging/windows/build.sh`, sempre pelo `cpu-proof-guard`.

## Etapas

- [x] 1. Script do Inno e prova silenciosa no Wine lacrado. Confira o progresso no log, as chaves depois de instalar e a saída delas depois de desinstalar. Uns 10 min, sem placa.
- [x] 2. Desenho em Rust e dump de quadros comparado com as stills do mock: 10 estados, 4 idiomas. Meça o custo de um quadro em 2x. Compilação em 4 núcleos, uns 5 min. Feito: diferença de 2,8 a 3,6% por quadro (borda e ângulo da órbita); texto a até 1 px, menos os itens do menu, 1 px CSS abaixo (acabamento). Quadro em 2x com 4 núcleos e a máquina em carga 21 a 28: mediana de 9,5 a 23,8 ms, pior 30,8 ms. Sem carga não foi medido.
- [x] 3. Janela Win32 e processo do setup. Compilação cruzada pelo guard. Feito: 40 MB depois de tirar os símbolos de depuração (57 MB antes).
- [x] 4. Ponta a ponta no Wine lacrado: instalar, abrir, erro e tentar de novo, X no meio, trocar idioma, `ui-lang` gravado, desinstalar. Capturas conferidas. Feito: 20 de 20 conferências, com TEMP de espaço e acento ausente na primeira tentativa (erro, depois sucesso), 192 DPI, instalador real (player com o mesmo SHA-256 do zip) e um setup de 10 s para o X: janela invisível para o Windows, 0 de processador escondida. O título de erro em japonês encostava nas bordas (o mock também): agora encolhe até caber em 640 px. O Wine só acha o atalho das Configurações registrado na máquina; o Windows também lê o do usuário.
- [x] 5. 🔍 `/code-review high` (extração, processo, gravação do `rpv.conf`). Feito: 10 achados, 9 corrigidos. Arrasto que ficava preso ao perder o mouse (Alt+Tab no meio); `ui-lang` lido e gravado como o player faz (sem diferença de maiúscula, `auto` e valor desconhecido respeitados, comentário e espaçamento mantidos); falha depois do X agora traz a janela de volta com o erro; troca de escala sem memória mantém a escala velha e não vaza; arrasto acompanha a troca de DPI; chinês tradicional abre em inglês; modelos com subpastas; versão do arquivo = versão do release. Fica: todo erro diz "feche o rpv e tente de novo" (setup sem conteúdo só acontece em build errado). Prova de novo no Wine lacrado: 24 de 24, com o caso novo da falha depois do X (captura conferida).
- [x] 6. Anexar `rpv-setup.exe` ao v2026.12.2. Commit local, handoff com SHA-256 e limpeza dos rascunhos A/B/C, do `fakehome` e do scratchpad. Feito: anexo `rpv-setup.exe` (40.156.160 B, conferido no GitHub). Depois, itens do menu subidos 1 px (centro do texto a 0,1 px do mock nos 4 idiomas) e anexo trocado: SHA-256 `0051fecf329df4ea36a4b795f887be46d1874bbb147306c4100afd6564ad18ef`.

## Riscos

- O progresso do Inno no modo silencioso pode não vir pelo evento. A rota 2 é ler o log do Inno.
- Windows sem fonte CJK desenha o nome do idioma em branco, sem falhar.
- Os nomes `setup` disparam a detecção de instalador do Windows. O manifesto pede `asInvoker`.

## Descartado

- Instalador próprio sem Inno (extração, registro, atalhos, desinstalador): mais código e mais risco pelo mesmo efeito.
- Gravar o padrão direto no registro: o Windows bloqueia (UCPD) e não é suportado.
- tiny-skia como dependência direta: o desenho fica no crate novo.
