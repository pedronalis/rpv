# CamFlow · Contornos, créditos e fluidez

Localizar e eliminar os cortes nos dedos de .hack//SIGN, protegendo a animação original.
Preservar os créditos de Orb e medir separadamente repetições e intervalos de apresentação.

## Contratos

Base de instalação 6e9f3eee em integra/rpv-final-1812. Comparação com cópia de 0.3.0 SHA-256 32db741d400055bce95c67e2c1f94e81d93e5371a4fd7998fdd2ffd8a2763645. Trabalho em fix/camflow-transicao-1812. p=/home/pedro/dev/worktrees/rpv-reproducao-1712/target/camproof-edges-1812.
- Analisar os mesmos pares (a_ns, b_ns, q12) em dump_pair (710 × 480, 1024/2048/3072) e encoded_picture (RGBA de 2560 × 1440, 2048 em produção). Mesmo perfil e arte original. Guardar gx, gy e deslocamento fracionário. Medir custo sem dump.
- camflow_zone usa textura RGBA8 por par (halo, proteção, liberação, translação). Conferir camflow_synth_plane e camflow_synth_rgb, inclusive FP16, nas mudanças de modo, saltos e cortes. Não interpolar redesenhos, não ampliar a região congelada, preservar grão.
- Limite atual da síntese em 1440p de 0,40 ms. Fila e cache sob os guardas do projeto. Sem publicação. Revisão independente do motor e da evidência visual.

## Etapas

- [x] 1. Diagnóstico da mão e saída final. Comparar originais, YUV e RGBA. Prova com bash "$p/once.sh" "$p" basehand 121.8 3.35 sample1 basepic 121.8 3.35 enc1. 25–45 min, PC livre para uso.
- [x] 2. Isolar a primeira divergência, provar falha com os dedos e texto fino no mesmo plano, conferir quadros retirados. 🔍 python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv-vkvideo --release --test motion_gpu --no-run e bash "$p/newtests.sh" "$p" "$bin" edges camflow_keeps_moving camflow_preserves_new. 40–90 min, PC livre para uso.
- [x] 3. Orb. Preservar os 1.957 pares confirmados da rolagem e verificar brilho, bordas e cenário na abertura. 🔍 bash "$p/direct7.sh" "$p" regression com o executável confirmado. 20–45 min, PC livre para uso.
- [x] 4. Classificar retenções nas dunas, conferir queda e investigar intervalos > 9 ms em 165 Hz sem dumps. 🔍 bash "$p/once.sh" "$p" basetimehand 119.6 6.3 timing basetimepan 101.65 5.45 timing. Calibrar A/A e comparar A/B por pares, separar repouso, primeiro segundo e reprodução estável. 35–70 min, PC livre para uso.
- [x] 5. Conferir no player as cenas da seção Regression scenes, revisão independente, instalação local atômica com backup e registro de versão. 🔍 Conferir hashes e scripts/warm-shader-cache.sh. 30–50 min, PC livre para uso.

Decisões e riscos. Conservar controles sem movimento. Descartar variante que desloque ou borre letras, invente traços, esconda o erro pela média ou retome movimento cedo na queda. Antes de instalar, rever a versão em uso, as outras sessões e a origem da compilação. Aguardas por uso, telas apagadas ou fila são adicionais.

## Resultado de 18/12

- Motor integrado no commit b6ad11d3. Na captura de .hack//SIGN EP1 aos 123,457 s, os desvios acima de 40 níveis na mão caíram de 190/427/323 para 0/0/0 nos três instantes. Na borda direita, de 166/419/449 para 0/0/0. O salto de cinco segundos também passou. Na revisão cega, os quatro recortes atuais preservam melhor os contornos. Uma linha fina ainda é perceptível no extremo direito ampliado.
- Em Orb, 1.957 pares da rolagem passaram sem perda ou clarão no meio. No player, 237 imagens da rolagem passaram nas três frações. Na abertura, em 15 instantes comuns, 8 de 125.658 amostras claras perderam mais de 40 níveis nas duas versões. Nenhuma caiu abaixo de 100. Uma linha independente que sobe sobre um fundo em movimento lateral ainda escurece no teste sintético das duas versões.
- Em 375 pares controlados de .hack//SIGN e Orb as decisões coincidiram. Nas dunas, 15 de 70 pares foram interpolados. Os demais ficaram retidos por movimento local excessivo (32) ou pelo histórico (23). Na queda, 111 imagens em comum coincidiram. GNOSIA manteve o erro médio em 46 quadros retirados. Em Hikaru aos 1.271 s, a câmera já estava ativa e seguiu ativa. Em Solo aos 173 s ficou desligada nas duas versões. Em um quadro do controle de Solo mudaram 20 pixels na faixa dos quatro pixels externos.
- Foram 10 pares A/A e 10 A/B sem captura. Rodada com sobrecarga preservada em time-disturbed-1655. Os pares 0, 1 e 9 foram repetidos. Na rodada válida, a versão instalada teve 0 intervalos acima de 9 ms em 9.615 e máximo de 8,35 ms. A anterior teve um intervalo de 9,24 ms ao iniciar. Sem VRR nem áudio físicos.
- Instalação oficial com cópia de retorno em target/installed-before-camflow-poses-1812. Aquecimento em 12 tipos de vídeo. Na cópia do instalado, odiff de 0% no recorte da mão. No quadro completo, o dither por ID explica o sentido das diferenças de até 1/255, inclusive na repetição da versão anterior. Em Orb, a verificação após instalação cobriu mais 165 imagens sem perda. A interpolação de MOV ProRes segue indisponível nas duas versões, com erro de formato em Motion::upload.
