# Câmera ligada junto com a restauração, sempre que a placa aguentar

## Para decidir (efeito prático)

- Hoje, com a restauração 2x acima de 640x480, a interpolação desliga sempre. Depois: a Câmera fica ligada junto.
- Se a placa não aguentar as duas, a Câmera sai primeiro e a restauração fica. Vale também para a restauração 1x (1080p), que hoje faz o contrário. A Câmera volta ao abrir outro arquivo.
- Vídeo decodificado pelo processador (Hi10) com a Câmera ligada: a restauração hoje age em 268 de ~970 quadros; com o conserto, 923.
- Panorâmica: sem a etapa 2, ~66 imagens de ~800 entram sem restauração (o "41" dito antes subcontava). Com ela, a meta é 0 fora da primeira imagem do arquivo. O 1080p instalado perde ~60 hoje e ganha o mesmo conserto.
- Custo a medir: se uma pausa ou busca derrubar a Câmera, a mudança da 2x não é instalada.
- Tempo: cerca de 4 h no total, com ~40 min de placa a ~35% no isolado e ~15 min de compilação em 4 núcleos. PC usável, 0 min parado. Revisão de código: até ~US$ 5.

## Base

Worktree `/home/pedro/dev/worktrees/rpv-espreme-20261130`, branch `espreme/2026-11-30`, `67c7437` (limpa; é a origem do instalado `36b94c60fb0d`). Sem push. Caminhos abaixo: `crates/rpv/src/`.

## Contratos

Ordem de queda (cada passo só com a rede comprovadamente atrasada; presa até `neural_new_file`):

| Arquivo | Instalado | Novo |
|---|---|---|
| 720p anime | 2x só; 1x + Câmera; nada + Câmera | 2x + Câmera; 2x só; 1x + Câmera; 1x só; nada + Câmera |
| 1080p | 1x + Câmera; nada + Câmera | 1x + Câmera; 1x só; nada + Câmera |

```rust
// neural.rs: the fixed cut becomes a reaction; "all" beside the 2x above 640x480 runs as camera
pub fn interp_beside(decided: Option<(Net, [u32; 2])>, yielded: &[(Net, [u32; 2])], mode: Mode) -> Mode
pub enum LateStep { Yield, GiveUp }
pub fn late_step(plan: (Net, [u32; 2]), yielded: &[(Net, [u32; 2])], interp: Mode) -> LateStep
// neural_slices.rs, Scheduler: only the two in-a-row counters; run, held and ready stay
pub fn forgive_late(&mut self)
// gpu_quality.rs, quality_neural
interp: Mode,                       // what the last `paired_mode` applied
interp_yielded: Vec<(Net, [u32; 2])> // keyed like `slow`, cleared in `neural_new_file`
// interp.rs
pub fn ahead_on_device<'a>(&mut self, next: Option<NextAhead<'a>>) -> Option<NextAhead<'a>>
// stats.rs: Beside2x renamed BesideNetwork; ui/text.rs: YieldsTo2x renamed YieldsToNetwork,
// the four languages lose only the "2x"
```

- `interp_beside`: `Off` só enquanto `decided` for exatamente um par que está em `yielded`.
- `late_step`: `Yield` se `interp != Off` e o par ainda não cedeu; senão `GiveUp` (o caminho de hoje).

### Trocas entre imagem original e inventada (etapa 2)

Causa (rastro, 14 gravações): 66 de 67 perdas caem na troca; em 720p nenhuma execução que teve o tempo cheio chegou atrasada. (a) Original para inventado (~36): só 1 imagem é adiantada, então a seguinte começa na hora em que já precisa aparecer. (b) Inventado para original (~30): a imagem já está restaurada sob o nome da mistura da câmera e o caminho do original não procura esse nome.

```rust
// gpu_quality.rs: one lookup, both draw paths; a saved picture answers to its raw id and to its camera copy's
struct SavedSlot { raw: u64, /* identity of the decoded picture behind key.picture */ .. }
fn find_saved(q: &Quality, key: &Key, raw: u64, copy: Option<u64>, grain: bool) -> Option<usize>
// direct path: draws the saved picture found under either name; else restores under the name the scheduler tracks
// both paths: a finished run for the next picture is stored in the slot not on screen, so the one after it starts
// need_b: synth.alpha > if synth.local { 0.0 } else { 0.5 }  (motion.wgsl: without `local` the far picture is never sampled)
// Camera, B not restored yet: A restored stays on screen (counted in the trace), never B classic
// main.rs 2553-2576: in Camera the offer is always the chain's (`next_ahead_frame`), not the kind on screen
```

- Não é a oferta por tipo previsto recusada em 28/11: não há previsão; a próxima imagem é aceita sob os dois nomes.
- Preço medido na simulação: 0 apresentações inventadas seguradas em 720p (até 5 apresentações por execução), 0 a 11 de 3.303 em 1080p. Até 4% das inventadas usam a imagem crua restaurada no lugar da mistura.
- Simulação (`scratchpad/sim2.py`, só leitura das gravações): "hoje" dá 68/69/65/68/66/3/35 contra 67/68/64/67/61/3/35 reais. Com o conserto sobra a primeira imagem do arquivo. A sobra no fim do clipe também aparece no "hoje" simulado e não existe no real. Cena que flutua (cadência estimada): 46 para 1.
- Profundidade: 2 imagens além da que está na tela, sem memória nova (2 vagas salvas + a saída pronta do agendador). Com engasgo simulado (2% das execuções 3x, 10% a 2x, rajada de 10 a 2x): 1 adiantada perde 42 a 91, 2 adiantadas perdem 2,0 a 2,5 (abertura + sobra do fim do clipe) e 0 a 0,7 invenção segurada; 3 adiantadas só ganham 0 a 0,5.
- Abertura: na primeira imagem do arquivo nenhuma execução começa (`run: None, next=None`), e ela fica original durante todo o preparo. Durante o preparo (abrir) e depois de busca, com nada na fila, começar a execução da própria imagem na tela e redesenhar quando ficar pronta (`refresh_due` já faz isso na pausa). Só nesses dois casos: em movimento foi recusado em 28/11 (trava o agendador). Teto 30 min; não segura a entrega.
- Limite conhecido: 142,9 Hz com 6 apresentações por execução não cabe (a ordem de queda cuida).

## Etapas

- [x] 1. **Processador (commit próprio, independente).** `ahead_on_device` reaproveita `device_frame` (`interp.rs:830`) e entra em `main.rs:2576`, único lugar que chama `set_next_frame`. Invariante: a oferta tem o mesmo tipo da imagem que está na tela (`mode != Off && unavailable.is_none()`, como em `own`). `say_once` quando `sliced_begin` recusa (`start_ahead`): nunca mais silencioso.
- [x] 2. **Trocas sem perda (commit próprio, independente da 3).** Contrato acima. Teste: adaptar `flips` de `~/.cache/rpv-camera/stand/rejected-predictive-offer.patch`, com 3 e 5 apresentações por execução: 0 sem restauração depois da abertura. Se o isolado não confirmar em 2 rotas, sai e vai ao Estacionamento com a medida.
  Feito em `3d07eff` e `bf4c9fe`; números na etapa 5.
- [x] 3. **Ordem de queda e fim do corte (um commit só, nunca o corte sozinho).** `interp_beside`, `late_step`, `forgive_late`; troca em `prepare_restore_endpoint` (`gpu_quality.rs:2861`): em `Yield` não mexe em `slow` nem no custo guardado. `paired_mode` (`:1489`) é a saída única do modo e guarda `interp`; `all` virando `camera` mostra `FullOff::Restoration` (texto já existe). Não mexer em `:869` e `:3915` (falhas, não atraso).
- [x] 4. **Testes.** Reescrever `interp_goes_off_only_beside_the_2x_network_above_480p_area`; cadeia inteira da tabela como função pura; `forgive_late` zera só os contadores e 3 atrasos novos voltam a disparar; ajustar `ui/data.rs:1616`, `ui/layout.rs:3239`, `stats.rs:207`. `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv` (~10 min).
  683 passaram, 0 falharam (em `6570e02`).
- [x] 5. **Medir (tabela abaixo, ~40 min).**
  Instalado × novo, imagens sem restauração: pan720 166,7 Hz 62-68 (sem o corte) × 0; pan720hw 63 × 0; pan1080 61 × 2 (abertura); hi10 778 × 1-2; mushoku03-tree 29 × 2; mushoku03-still 37 × 2; arslan-105 400 × 1; bok720 2. 142,9 Hz: pan720 61 × 0, pan720hw 65 × 0, pan1080 56 × 2. Nenhuma recusa, nenhuma queda em pausa e buscas, nenhuma invenção segurada. Tremor igual (mediana igual, 0% acima de 3 ms). Derivados: 704x480, 1024x576, 960x720 e 720p60 sem queda. Queda forçada na ordem da tabela, arquivo novo volta com as duas. Painel pt e en conferido.
- [x] 6. 🔍 `/code-review high` (concorrência e motor); corrigir o que reprova.
  10 achados. Corrigidos em `6570e02`: 1 (o player fechava se faltasse memória de vídeo: falha forçada derruba o antigo 3 de 3 e o novo segue 3 de 3), 2, 3, 5, 6 e 9; trocar a interpolação mostrava 2 imagens originais em 720p, agora 0. 4 e 7 não procedem. 8 e 10 sem efeito visível: Estacionamento. Remedido depois do conserto: pan720 0, pan720hw 0, pan1080 2, hi10 1, arslan-105 1; buscas na pausa em pan1080 4-5 × 4-5 (3 pares).
- [x] 7. **Instalar.** Conferir que o instalado ainda é `36b94c60fb0d`; volta em `target/installed-before-camera-junto-20261201/`; copiar e renomear; `scripts/warm-shader-cache.sh`; origem, SHA-256 e volta em `handoff.md` (commit local só desse arquivo); conferir `cmp`.
  Instalado 01/12 18:20: `6b33063fbeee` (`6570e02`), volta `36b94c60fb0d`, cache aquecido.
- [x] 8. **Limpeza.** `target/` da worktree, `bin/C1`, clipes temporários; `estado.md`.
  Feita em 01/12.

## Medição (isolado, `--interp all`, cópia byte a byte do instalado × novo, intercalado)

Guarda: player dele fechado, isolado livre, placa < 25%, sem `ik-llama-server`, sem Xid. Rodada atrapalhada é renomeada e repetida. Harness: `D=~/.cache/espreme/rpv/20261130/harness` (`c2x.sh`, `rel.sh`, `uphz.sh`, `fix144.sh`), uma execução por caso.

| Caso | Passa se |
|---|---|
| Abrir e 3 buscas | primeira imagem restaurada antes de andar (hoje fica original); abertura não fica mais lenta |
| pan720 e pan720hw, 166,7 e 142,9 Hz | 0 imagens sem restauração fora da abertura (hoje 64 a 68); perdidas de tela até 2 acima do instalado; inventadas seguradas contadas |
| hi10 e bok720 | ≥ 900 de ~970; ≥ 1.650 de 1.676; 0 recusas no log |
| pan1080 | 0 fora da abertura (hoje 61); perdidas de tela até 2 acima |
| Cena que flutua (`mushoku03-tree`, `mushoku03-still`) e corte (`arslan-105`) | sem restauração ≤ instalado; tremor igual |
| 2 trocas do pan720hw, quadro a quadro | sem salto de grão nem de brilho, captura conferida |
| 704x480, 1024x576, 960x720 e 720p60 (clipes novos, derivados com ffmpeg) | restauração não cai; 720p60 pode ceder a Câmera, nunca a 2x |
| Pausa de 10 s e retomada, e 3 buscas, em pan720 e hi10, nos dois Hz | nenhuma queda (nem Câmera, nem rede) |
| Queda forçada (`ESPREME TEMP` que faz `settled_late` após N quadros, removido antes do commit) | ordem da tabela; contador da rede segue subindo depois que a Câmera sai; motivo certo no painel; arquivo novo volta com Câmera |
| Painel I em 2560x1440, pt e en | texto certo, captura conferida |

Pausa, busca ou 2x falhando: a etapa 3 sai da instalação; 1 e 2 são instaladas.

## Riscos

- Sobrecarga real da placa (outro programa, PC do João) não é reproduzida: a queda forçada prova a ordem, não o momento.
- A Câmera sai depois de 3 quadros seguidos atrasados (cerca de 125 ms); um tropeço custa a Câmera até o próximo arquivo.
- As trocas mexem no motor de desenho: simulação não é o player; só a medição da etapa 5 fecha o 0.
- Memória de vídeo com 2x + Câmera em placa menor: não medida.

## Descartado

- Só apagar o corte: a placa sem folga perderia a 2x e ficaria com a Câmera, contra a regra da restauração.
- Câmera que volta sozinha no mesmo arquivo: ficaria ligando e desligando à vista.
- Adiantar 3 imagens: +59 MB de memória de vídeo por vaga em 2560x1440 para 0 a 0,5 perda a menos.
- Atrasar também a imagem original até 3 apresentações: com 2 adiantadas não evita nenhuma perda em movimento e atrasaria quadro do arquivo.
- Tratar o original parado como inventado com peso 0 (um caminho só): redesenharia a tela parada a cada apresentação, hoje não redesenha.
- Novo limite fixo por tamanho: erra em placa mais fraca e em 60 q/s.

## Em resumo

Faz: A Câmera fica ligada junto com a restauração e a panorâmica deixa de perder imagens restauradas.

- Restauração 2x com a Câmera | a interpolação desliga sempre | as duas ligadas juntas
- Panorâmica em 720p com a Câmera | cerca de 66 imagens sem restauração | nenhuma em movimento
- Placa que não aguenta as duas | a restauração some, o movimento fica | o movimento sai, a restauração fica

Tempo: cerca de 4 horas, com o PC livre
Custo: até US$ 5 de revisão de código
Telas: nenhuma tela nova
Aprovar junto: instalar a nova versão, com volta guardada (seção Etapas)
