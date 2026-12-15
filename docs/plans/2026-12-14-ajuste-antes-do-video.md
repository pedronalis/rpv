# Ajuste à placa antes do episódio, com a tela do traço

Objetivo: o ajuste à placa (já no branch `feat/fit-to-card`, `0cb052a6`) passa a acontecer antes do episódio. O vídeo roda mudo sob uma tela própria, e depois o episódio começa do zero no nível que coube.
A tela é a versão escolhida pelo Pedro em 14/12 (`.preview/ajuste-a-placa/telas/v2/variant-b.html`). Um traço ao vivo da carga da placa passa sob uma linha de limite. Cada degrau que cai aparece escrito em itálico e riscado. O par que coube fica em âmbar, e o traço desce e vira a barra de progresso.

## Contratos

- **Base:** branch `feat/fit-to-card`, `0cb052a6` (instalado, SHA-256 `6813da04…882b`, volta `target/installed-before-fit-1412/rpv`).
- **Quando aparece:** só quando `App::fit` existe no primeiro vídeo e a placa ainda não tem a marca `fitted-gpu`. Placa já marcada: nada muda.
- **Pré-roll:**
  - Ao abrir o vídeo com `fit` ativo, o player guarda o estado de mudo e silencia o áudio.
  - O vídeo toca a partir de 0 por baixo da tela, e as legendas ficam escondidas.
  - Em `Step::Done`, a tela mostra o par por ~1 s. Em seguida o player faz `seek_to(0)`, devolve o mudo de antes e a tela faz a transição para a barra (~1 s).
- **Saída antecipada:** pausa, busca, troca de faixa ou de ajuste de imagem/movimento durante a tela encerram a tela, voltam a 0 e devolvem o som.
  - Se a pessoa mexeu em imagem ou movimento, vale a regra atual: `chosen_by_hand` para o ajuste e marca a placa.
  - Nos outros casos, o ajuste segue durante a reprodução, como hoje.
- **Tempos:** `WARM` 1 s e `WINDOW` 2 s, valendo para os dois casos. A primeira leitura sai em ~3 s e cada degrau acrescenta ~3 s.
- **Traço:** `carga = picture_cost_ns / refresh_period_ns`, suavizada por média exponencial e amostrada a cada atualização de tela. A linha de limite fica em `fit::LIMIT` (0,8).
- **Dados para a tela:** `UiData::fit: Option<FitView>`, com:
  - `t: f32`, os segundos de tela;
  - `trace: Vec<(f32, f32)>`, pares (t, carga);
  - `drops: Vec<(f32, f32, String)>`, cada degrau com t, a carga no pico e o nome no idioma do player;
  - `settled: Option<(f32, String, String)>`, o par Imagem · Movimento que coube;
  - `leaving: Option<f32>`, o progresso da transição de 0 a 1.
- **Desenho:** `ui/layout.rs` `fn fit_screen`. Usa só retângulos, círculos e texto. A linha é feita de colunas verticais de ~3 px.
  - Sombra sobre o quadro: `rgba(5,6,9,.66)`.
  - Cabeçalho do episódio: o mesmo `episode()`.
  - Título com 1 frase, em `Msg::FitTitle` e `Msg::FitNote`, nos 4 idiomas.
  - Nomes riscados em itálico.
  - Par em `#ecb86e`.
- **Teste de tela:** `--ui-test ajuste` (fixture com traço, 4 degraus e o par) e `--ui-test ajuste-meio` (meio da medida).
- **Log:** as linhas atuais `rpv: fit: …`, mais `rpv: fit: screen on` e `rpv: fit: screen off at <t>`.

## Etapas

- [x] 1. **Pré-roll sem tela.** Mudo, legendas escondidas, saída antecipada, `seek_to(0)` no fim e os novos tempos. Os testes puros do `fit` são atualizados.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv fit` verde (~3 min). No hypr-isolado, com `RPV_TEST_FIT_SCALE=40`, o log mostra os degraus, depois `busca=0.000` e o mudo devolvido. Sem a escala, o log mostra `fits` em ~3 s e `busca=0.000` (~10 min, PC livre).
  - 🔍 /code-review: mexe em estado de reprodução e grava dado.
- [x] 2. **A tela.** `FitView`, `fit_screen`, os textos nos 4 idiomas e as fixtures `--ui-test`.
  - Prova: capturas `--ui-test ajuste` em 2560x1440 e nas larguras do projeto, sem corte e sem texto sobreposto. `fidelidade-visual` contra `v2/shots/b-settled.png` e um quadro do meio da animação (~15 min).
- [ ] 3. **Prova no player inteiro e instalação.** Gravação no hypr-isolado com escala 40: a tela aparece, o traço cai e o episódio começa do zero com som (~10 min).
  - Em seguida: instalação com cópia de volta, `warm-shader-cache` e o handoff atualizado.
  - Mostrar ao Pedro o vídeo da gravação no Visor ou num artifact.

## Riscos

- O overlay é refeito a cada quadro enquanto a tela anima (~3 a 25 s, uma vez por placa). O custo fica na linha de desenho, não na GPU. Ele entra na carga medida, mas é pequeno perto da imagem.
- Placa muito fraca: 7 degraus × 3 s dão ~21 s de tela. Isso é aceito por ser uma vez só.
- Vídeo curto (menos de ~6 s): o fim do arquivo encerra a tela e o ajuste segue no próximo vídeo.

## Decisões

- **Adotado:** medir com o próprio vídeo tocando mudo sob a tela. É o mesmo cronômetro do ajuste atual, sem segundo motor fora da tela.
- **Descartado:** medir fora da tela com outra instância da GPU, porque duplica memória e não mede o caminho real.
- **Descartado:** uma tela parada sem animação, porque o Pedro escolheu a versão animada.
