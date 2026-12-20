# Reprodução, imagem e confiabilidade

Partir da instalação Ondas 3+4 (ba3d623a, HEAD documental b1e58f3e). Preservar a abertura rápida, o áudio contínuo, os idiomas e o histórico em toda troca.
Medir a experiência do perfil real, com estado descartável, antes de promover o executável local.

## Contratos

- Manter Playback::open_with(path: &Path, prefs: &Preferences) e Result. Classificar por idioma, default e índice. Pular só candidatos incompatíveis. Não esconder arquivo corrompido. Recalcular legendas pelo áudio em uso.
- Limitar a leitura adiantada por bytes, pacotes e tempo. Manter ordem e tempos e limpar em busca. Sem reter mais superfícies de vídeo nem mudar o relógio de áudio.
- Manter as quatro colunas históricas de posicoes.tsv (caminho, segundos, áudio, legenda), trava e substituição atômica. Salvar progresso fora da interface a cada 30 s de reprodução e na pausa. Separar medições da conta real.
- Respeitar os idiomas da interface e escolhas manuais. Restaurar com Rust, redes e shaders do RPV, sem nitidez artificial. Medir blocos, linhas, grão e cadência. Voto de detalhe 3× e tela 1440p antes de promover rede.
- CPU = python3 scripts/cpu-proof-guard.py --heavy -- . TELA = python3 /home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py com comando direto. Testar apenas cópia no Hyprland isolado. Nunca contornar saída 75 ou alerta Xid. Nenhum push ou envio. Estimativas abaixo em minutos de máquina, zero de PC parado.

## Etapas

- [x] 1. Escolha de faixas, catálogo Ogg, troca e retomada. CPU cargo test -j4 -p rpv --lib playback, 3–8 min na primeira compilação. Comparar MKV, MP4 e Ogg de várias faixas.
- [x] 2. Áudio tardio no caminho direto e no trabalhador, testes de amostras reais e integração contínua. CPU cargo test -j4 -p rpv --lib playback e TELA em VOB/MPG e controles, 5–15 min. Conferir saída em vez de só decodificação.
- [x] 3. Legendas externas, retomada periódica e histórico isolado. CPU cargo test -j4 -p rpv --lib e testes de prioridade de legendas, 4–10 min.
- [x] 4. Unificar extensões, conferir MJPEG e TTA, setas e inibição de ociosidade Wayland. CPU cargo test -j4 -p rpv e TELA, 5–12 min.
- [x] 4a. Aplicar o desenho aprovado por Pedro para o tempo real do salto e o idioma da faixa alternativa. Implementação e prova fora da tela na etapa 6a de `2026-12-19-proximos-rpv.md`. A captura na janela segue na etapa 6b.
- [x] 5. Ajuste de GPU por situação, custo frio e quente, seleção de restauração e preservação do grão em 480p, créditos rápidos. CPU cargo test -p rpv --lib e scripts/phase7-offscreen-guard.py com os testes selecionados, TELA com perfil real. 10–35 min. Sem promover rede sem voto.
- [x] 6. Verificações de modelos, medição de abertura real, atualização em cópias e recuperação. CPU cargo test -j4 -p rpv --lib update e cargo check --target x86_64-pc-windows-gnu -p rpv, 5–15 min.
- [ ] 6a. Validar o instalador, a versão portátil e a atualização em Windows real. Antes de publicar, garantir que a 2026.12.9 receba a ponte 2026.12.12 pelo canal de distribuição.
- [x] 7. Revisão independente, integração, instalação reversível e aquecimento. CPU cargo build -j4 --release -p rpv --bin rpv, TELA e scripts/warm-shader-cache.sh, 8–25 min. Comparar hashes antes da troca.

## Riscos e decisões

Nova árvore isolada para preservar o trabalho local. Sem treinar modelo por padrão, sem aumentar fila de quadros da GPU e sem rebaixar a instalação. Se a evidência contradizer uma hipótese, atualizar a decisão e conservar os controles. Instalações ou publicações de terceiros ficam fora do escopo.

## Registro de 17/12

- Árvore de execução em `/home/pedro/dev/worktrees/rpv-reproducao-1712` no ramo `feat/reproducao-1712`. Preservada a instalação Ondas 3 e 4 de `ba3d623a`, com base documental `b1e58f3e`.
- Provas de imagem em `9e0cd1c4`, reprodução em `f9d095d1`, relógio e pontos de busca MPEG em `9a6f532a`, seleção de testes de CI em `4ba5f970`. O código do player não mudou depois de `9a6f532a`.
- Passaram 808 testes do player e assinatura na seleção principal. Ficaram 23 ignorados e 27 filtrados. Mais 46 testes dos componentes MPEG passaram, com cinco ignorados. O Clippy passou nos oito pacotes afetados e o binário Windows passou no cargo check. Conferidos 45 arquivos de 41 extensões e 1.026 posições de 12 amostras. A saída de som foi simulada na função de entrega, sem dispositivo físico.
- A análise de imagem manteve os pesos atuais. Aumentar a limpeza em 480p reduziu a resposta ao grão de 0,938 para 0,881 e piorou a precisão das linhas. Dez provas GPU passaram. Sem promoção de rede ou edição da preferência manual.
- Etapa 4 com avisos de áudio e salto na tela ainda dependentes de aprovação do desenho. Os registros internos já indicam os dois eventos.
- Etapa 6 com 12 verificações de atualização local e código histórico da ponte testado. A 2026.12.9 não detecta a 0.3.0 diretamente. Oferta pública da ponte, instalador e portátil no Windows real seguem sem prova. Nenhuma publicação.

## Verificação de 18/12

- A seleção final passou em 213 s com `python3 scripts/cpu-proof-guard.py --heavy -- bash target/proof/recheck.sh`. O teste separado de busca MPEG cobriu 1.026 posições em 12 arquivos com erro de até um quadro.
- A rodada de `bash target/proof/final-screen.sh` de 08h55 a 08h58 usou o guardião de tela principal e Hyprland isolado em 2560 × 1440 a 60 Hz. A conferência em `target/proof/verify-display.sh` passou. A cópia final acertou os saltos em sete arquivos, a troca de faixas e a retomada após interrupção em 426,955 s. O primeiro quadro foi enviado em 455, 466 e 477 ms com o perfil de Pedro. Uma abertura de cada resolução, sem prova de HDR ou VRR físicos.
- Instalação atômica local em `~/.local/bin/rpv` às 08h59 BRT. Código de `9a6f532a4e9699bb1a84ed080081affa0d54c5a0`, SHA-256 `8daf84f672ed748901acb632cf5fc4127922d60af40d7578d0c4ca992e570bdf`. O atalho só mudou nos tipos MIME. Binário anterior e atalho preservados em `/home/pedro/dev/active/rpv/target/installed-before-reproducao-1712/`. SHA-256 anterior `d392582e12a5edd854de75b7d4549e5fb79c9119c1d7b94a2a2f13c964314601`.
- `scripts/warm-shader-cache.sh` concluiu 12 tipos de vídeo sob o guardião de tela, sem alerta Xid. Pelo guardião CPU, `bash target/proof/final-verify.sh` confirmou os dois executáveis byte a byte, o atalho e a página em 1440 e 390 px. Relatório na árvore principal em `.preview/execucao-rpv-1712/index.html`. Sem publicação.
