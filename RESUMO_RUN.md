# Rodada 2 encerrada (2026-11-25): frentes 1 a 3 e fechamento

## Feito

- Frente 3 (primeira abertura): poda dos passes mortos nos shaders do 1º quadro (42f5493), motor de movimento
  construído em outra thread (b755b3f), testes da poda apertados (4bf3226), espera da placa da interface sob a trava
  de envio (58a8558), consertos da revisão de código (0641029). Medida final intercalada (f3/m5, mediana de 3,
  anime1080, rede 1x, máquina com carga 9 a 15): frio 4,871 → 2,590 s, quente 0,428 → 0,410 s, pico igual (1,3 GB).
  Rodada avulsa com a máquina mais quieta: 2,235 s. Meta de 2 s não provada: linha `parcial`.
- Fechamento: `~/.cache/espreme/rpv/20261125-r2/estado.md` em `fase: 4-fechamento`, uma linha fechada por frente;
  `~/.cache/espreme/rpv/20261125-r2/relatorio.md` com antes e depois, o que voltou, o que pede OK, instalação com
  volta (binário `bin/F3C5/rpv`, sha256 592b379d…) e o comando do pacote do Windows. Hyprland isolado desligado.

## Ficou

- Meta de 2 s na abertura fria: sobra o shader de conversão (~1,6 s), que carrega opções de tempo de execução
  (redução de banda, grão, anti-halo); separar é o próximo passo grande, no relatório.
- Trava de ~0,7 s quando a rede 2x liga no 720p de 10 bits: igual na base, não mexida.
- Achados da revisão não mexidos (decisão 31).

## Como verificar

- `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1` (e 2, 3); `git log --oneline 1b53650..HEAD`.
- `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv --lib` (499 passaram) e
  `... cargo test -p rpv-image-vk --lib` (67 passaram).
- Abertura fria: `bash ~/.cache/espreme/rpv/20261125-r2/f3/medeN.sh m5 <anime1080.mkv> 3 H0c F3C5` dentro do
  isolado (`hypr-isolado up 1920x1080 --out $R/isolado --bind $R`).

## Próximo pedaço

Nada: rodada encerrada. Não repetir: `cargo fmt -p rpv` (reformata dezenas de arquivos alheios).

# Frente 3: histórico do pedaço 1

## Plano do pedaço 2 (histórico, já feito)
- Feito (frente 3): 42f5493 poda; b755b3f motor de movimento em outra thread; 4bf3226 testes da poda apertados
  (decisão 29); 58a8558 trava na espera da placa da interface (decisão 30); 0641029 consertos da revisão
  (decisão 31). Prova de interpolação no vídeo da CPU e da placa: m3/ip-cpu10*, m3/ip-c5-* (decisão 32).
  Suíte do player 499 ok. Binários: bin/H0c (base), bin/F3C5 (final = 0641029).
- Próximo, nesta ordem:
  1. Medida final intercalada H0c contra F3C5, mediana de 3, frio e quente, anime1080 (`f3/medeN.sh`), saída `f3/m5`;
     atualizar a linha `[frente 3]` com ela (manter m4 como histórico).
  2. Fechamento: estado `fase: 4-fechamento`, `relatorio.md` (frentes 1-3, o que voltou, o que pede OK, instalação com
     volta a partir de e3a2f14 com cópia em ~/dev/active/rpv/target/installed-before-espreme2-20261125/, comando do
     pacote Windows), `hypr-isolado down`, árvore limpa, RESUMO final.
- Não repetir: medir com a máquina sob carga pesada; caminho de saída relativo no isolado; `cargo fmt -p rpv`
  (reformata dezenas de arquivos alheios: formatar só o arquivo mexido).

# Frente 2: pausado sem redesenhar (rodada 2, 2026-11-25) — encerrada, resolvida

## Feito

Pausado, o player parou de redesenhar a mesma imagem: 62 quadros/s caíram para 0, com a CPU do player de 2,2% para
0,3% e a placa ocupada só pelo player de 9,5% para 0%. Tudo que muda a tela pausada continua aparecendo na hora: aviso
de volume (aparece e some), painel, hover, seek pausado com quadro e legenda novos, legenda desligada e religada, saída
da tela cheia e janela redimensionada. Tocando, nada mudou: nenhuma atualização perdida e o mesmo ritmo nos dois builds.
Commit `6f39efe` (local, sem push). Linha `[frente 2]` na tabela de `~/.cache/espreme/rpv/20261125-r2/estado.md`;
decisões 17 a 22 em `DECISOES_RUN.md`.

Fontes de mudança da tela pausada (todas cobertas pela guarda, que compara no efeito):
1. Eventos de janela (mouse, clique, roda, teclado, IME, arrastar arquivo, redimensionar, escala, foco, expor): todo
   evento acorda o laço; redimensionar/escala recriam a cadeia de imagens e obrigam a apresentar; expor e
   `Occluded(false)` obrigam a apresentar.
2. Interface: barra (sempre visível pausado, como antes), hover, painéis, aviso de 1,5 s, contagem do próximo
   episódio: entram na chave da interface; prazos pegos pelo despertar de 50 ms.
3. Texto e interface renderizados em outra thread e legenda rica: enquanto pendentes, desenha como antes.
4. Rede de restauração em fatias (rodada do quadro pausado, refresco, quadro seguinte adiantado), plano em outra
   thread, rede de movimento em par: enquanto houver trabalho, apresenta como antes.
5. Seek pausado, troca de faixa ou de modo, opções: mudam o quadro ou a chave.
6. Primeiro quadro depois de pausar: a chave da interface muda (barra aparece).
7. Sondados no laço (seletor de arquivo, arrastar, IME): rodam a cada despertar.
8. Cadeia de imagens recriada (fora de data, HDR, tamanho): obriga a apresentar.
9. Pré-rolagem (abertura), tocando, teste de interface e dump de quadro: nunca segura.

## Como verificar

- Medida: `~/.cache/espreme/rpv/20261125-r2/harness/parado.sh <J1p|P0> <clipe> <saída.json>` dentro do isolado
  (`hypr-isolado up 1920x1080 --out $R/isolado --bind $R`); resultados em `parado/s1-3-*.json`.
- Prova visual: `harness/prova.sh <tag>`; capturas lado a lado (novo à esquerda, antigo à direita) em `prova/cmp/` e
  `prova/c1.png`, `c2.png`, `c3.png`; contagem de apresentações por passo impressa pelo script.
- Testes: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv --lib` (499 passaram na segunda rodada;
  na primeira, 1 teste de relógio de áudio oscilou, decisão 21); os novos: `a_paused_frame_is_idle_only_once…` e `a_still_picture_waits…`.

## Ficou

- Pausado a barra não some sozinha (comportamento de antes, decisão 18).
- Com a rede de movimento ligada sozinha (interpolação completa sem restauração), pausado continua redesenhando como
  antes: a guarda não segura nesse modo. Não medido: a rede se desligou sozinha em 7 de 8 tentativas (decisão 23).
- Logo depois de voltar a tocar, a rede de restauração às vezes se desliga por não acompanhar: 2 de 6 vezes no build
  antigo e 2 de 6 no novo (decisão 20). É o que o Pedro perceberia; não é efeito desta mudança.
- Watt da placa inteira não isolável com a área de trabalho do Pedro na mesma placa (decisão 19).

## Fim da frente 2 (histórico)

Nada: frente 2 encerrada. Não repetir: medir só a placa inteira (ruidosa); `hypr-isolado key` sem `-k`.

# Frente 1 (encerrada)

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme2/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme2-20261125`), base `1b53650` (contém `e3a2f14`, instalado). Estado da skill:
`~/.cache/espreme/rpv/20261125-r2/estado.md`. Rodada 1: `~/.cache/espreme/rpv/20261125/`.

## Feito

- Pedaço 1: 86ce1b3 ladrilho da entrada na 32→32 (rede 2x); 0724958 embaralhar+somar numa passada (int8).
- Pedaço 2: b4ac951 pesos da camada na memória compartilhada do grupo (formas de vários pixels); bcf2568 o mesmo na
  forma de 1 pixel (até 32 KiB); dcd856c 24→24 com 2 pixels por invocação; c08b0f9 pesos do grupo lidos de 4 em 4.
- Pedaço 3: 2244171 conv 1x1 da entrada da rede 2x calculada no passe final (rede 2x 4,25 → 4,02 ms).
- Player, linha "neural plan" total_ms, intercalado na mesma sessão contra o build instalado (e3a2f14), no fim do
  pedaço 3: rede 2x 720p 8,73 → 4,00 ms (−54%); rede 1x 1080p 6,90 → 3,69 ms (−47%). Arquivos `player/f1-*`, `player/f3-*`.
- Saída idêntica byte a byte em todos os commits: int8 e fp32 nas duas redes, 1270x714 (grupos parciais na borda),
  par da rede de movimento. `cargo test -p rpv-nn --lib` 41 ok; teste das redes reais (ignorado por padrão) ok.
- Descartados (medidos): grupo de 16 linhas (EMPATE −2,9%/−0,8%), 4 e 32 linhas, leitura larga na forma de 1 pixel,
  4/3/1 pixels e ladrilho na 24→24, 4/3 pixels e sem ladrilho na 32→32 (todos piores); passe de entrada reescrito
  (EMPATE −1,9%/−0,6%); saídas com 2/4 pixels; soma final da rede 1x dentro da última camada (EMPATE −2,7%, teto 3,3%).
- Frente 1 encerrada: todos os candidatos que a medição por camada apontou foram medidos; não há outro identificado.
  Não medido de novo: o teto das camadas principais (~80% do quadro) depois dos pesos no grupo. Não medido: placa do
  testador (sem RTX), por isso a linha da tabela fica "parcial".
- Fora do escopo, só registrado: o cache de custos do player não muda quando os shaders mudam (decisão 12).

## Fim da frente 1 (histórico)

- Nada a fazer nesta frente: o pedaço 3 fechou com 2244171 (−5,5% na 2x) e a soma final da 1x medida e revertida
  (EMPATE, decisão 16). Sem CONTINUA_RUN.
- Cortes abaixo do piso, cada um com a sua medida, na rede 1x: passe de entrada reescrito ~0,07 ms (`bin/J9/diff.txt`),
  soma final na última camada ~0,11 ms (`bin/A1/diff.txt`), no estado da skill.
- Se houver nova rodada: medir de novo o teto das 24→24 e 32→32 (sem pesos, sem entrada) antes de escolher candidato.
- Não repetir: os descartados acima, os do pedaço 2 e os da rodada 1.

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`; números em
`~/.cache/espreme/rpv/20261125-r2/medidas/` e `player/`.
