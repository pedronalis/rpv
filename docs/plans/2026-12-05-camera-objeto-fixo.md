# Câmera: fundo suave quando a câmera acompanha um objeto ou há letras fixas

Objetivo: nas cenas em que a Câmera hoje congela a imagem inteira porque uma parte grande da tela não anda com o fundo (robô 3D que a câmera acompanha, legendas de nome fixas), o fundo passa a andar suave e o que é fixo na tela fica idêntico ao arquivo, sem contorno sujo. Pedido do Pedro em 05/12 ("a câmera ainda tá ruim pra 3d"; "toque o trabalho até acabar").

## O que foi medido (05/12, player instalado, `target/interp-rot-text/robo/`)

- Robô + cidade (Bokurano 18, 14,5 s): 120 de 120 pares congelados inteiros; a cidade anda 17 px por quadro a 24 quadros.
- Legendas do Arslan (423,3 s): 107 de 107 congelados; panorâmica de 10 a 32 px por quadro a 24 quadros.
- Robô andando com câmera parada (44,7 s): a Câmera não constrói nada, por desenho. Fica fora deste plano.
- Com a trava desligada (`RPV_CAMERA_HOLD=0`): o fundo sai limpo (erro 6,31 → 0,72 e 4,18 → 0,50) e o robô fica inteiro por dentro, mas o contorno do robô ganha uma faixa escura de 8 a 15 px em todo par, as legendas rasgam e a mão com a garrafa rasga.
- Modo "tudo": contorno melhor, mas o interior do robô vira blocos de 8 px e as legendas continuam rasgadas.
- Zoom e rotação no modelo de câmera não são necessários: só translação já leva o fundo do Arslan a 0,5.

## Contratos

Base: `fix/interp-letras-3d` `b6af7f8` (o instalado saiu de `d668ce7`). Branch `fix/camera-objeto-fixo`, worktree `/home/pedro/dev/worktrees/rpv-camera-objeto-fixo`. Código em `crates/rpv-vkvideo/src/motion.wgsl` (`source`, `source_delta`, `stays_at`, `stays_at_pair`, `layer_share`, `layer_alone`, `synth_point`, `synth_canvas`, `hold_cell`, `held_pair`) e `motion.rs` (`CAMERA_HOLD`).

- **K1, faixa do contorno.** Ponto levado pela câmera cuja origem em `a` cai em conteúdo fixo na tela usa a origem em `b`, e vice-versa. Nenhum pixel de objeto fixo aparece fora do contorno dele; nenhum pixel de fundo é arrastado para dentro.
- **K2, traço fino fixo.** Letra ou moldura fixa na tela sobre fundo em movimento fica igual ao arquivo sem depender do voto de 17 em 25 vetores de `layer_alone`. Só vale com passo de câmera de pelo menos ~3 px; não pode reabrir os quadradinhos de 13/11 (boca e olhos num rosto que anda com a panorâmica não são fixos na tela).
- **K3, desenho que muda andando com a câmera** (mão, garrafa, boca): vai inteiro com a câmera, com o desenho de um quadro só; nunca cortado em pedaços segurados e levados.
- **K4, trava de quadro inteiro.** Continua como recuo, julgada pelo que o modelo novo não explica (nem câmera, nem fixo na tela, nem faixa de contorno). Dentro de um plano, no máximo uma troca de estado. `RPV_CAMERA_HOLD=0` segue desligando a trava. Nenhuma chave nova.
- Objeto com movimento próprio diferente de zero e da câmera: fora do escopo; cai na trava como hoje.
- Sem código, shader ou modelo de terceiros; sem dependência nova.

## Etapas

- [ ] 1. **Motor e testes sintéticos.** Testes novos em `crates/rpv-vkvideo/tests/motion_gpu.rs` que falham antes: (T1) traços de 2 a 3 px fixos sobre fundo de duas camadas andando; (T2) objeto opaco fixo sobre fundo andando 17 px, com o quadro do meio conhecido. Prova: T1 com erro de traço ≤ 1 nível e fundo na posição do meio; T2 com erro na faixa de um passo de câmera ao redor do contorno ≤ 1,5 vez o erro do fundo; testes existentes iguais a antes (a falha antiga de `camera_motion_follows_a_real_anime_pan` não conta). Custo: ~15 min de compilação pelo guard, segundos de placa.
- [ ] 2. **Cenas reais.** Player de teste do worktree, cópia fora de `~/.local/bin`; `robo/diag/metrics.py` nas cenas robô + cidade e Arslan 424. Prova: 0 par congelado dentro do plano nas duas; erro do fundo ≤ 1,0; erro na parte fixa não pior que hoje (2,82 no robô); faixa do contorno ≤ 3,0 no robô (hoje 2,70 congelado, 5,02 sem trava); caixa das legendas igual ao arquivo (≤ 1 nível); 0 par atrasado. Mão e garrafa: até 3 tentativas; depois veredito honesto. Custo: ~25 min de placa fora da tela.
- [ ] 3. **Não piorar.** Mesma captura em `arslan-420`, `arslan-466`, `e3-s3`, `mushoku-pan` e na panorâmica do Bokurano 18 de 20:05 (cena dos quadradinhos). Prova: tabela inteiro/livre por par ao lado da de hoje e folhas conferidas; custo da síntese dentro do teto de hoje, medido só aqui. Custo: ~30 min de placa.
- [ ] 4. **Página de voto.** Hoje contra novo, às cegas, lado a lado, ampliável, vídeos juntos, em `.preview/camera-voto/`. Instalar só se o Pedro preferir o novo.

## Riscos

- Suavizar o fundo e manter o objeto a 24 quadros já empatou no voto de 05/12 (panorâmica de 5 px). Aqui o passo é de 17 a 32 px; o voto decide.
- K2 reabrir os quadradinhos de 13/11: por isso a cena de 20:05 entra na etapa 3.
- Troca de estado no meio do plano aparece como mudança de suavidade: K4 limita a uma.

## Decisões

- Movimento próprio medido por ponto (terceiro estado) descartado nesta rodada: no modo "tudo" ele picota o interior do robô em blocos e rasga perna rápida.
- Modelo de câmera com zoom e rotação descartado: não melhora nenhuma das três cenas.
