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

- [ ] 1. 🔍 Escolha de faixas, catálogo Ogg, troca e retomada. CPU cargo test -j4 -p rpv --lib playback, 3–8 min na primeira compilação. Comparar MKV, MP4 e Ogg de várias faixas.
- [ ] 2. 🔍 Áudio tardio no caminho direto e no trabalhador, testes de amostras reais e integração contínua. CPU cargo test -j4 -p rpv --lib playback e TELA em VOB/MPG e controles, 5–15 min. Conferir saída em vez de só decodificação.
- [ ] 3. 🔍 Legendas externas, retomada periódica e histórico isolado. CPU cargo test -j4 -p rpv --lib e testes de prioridade de legendas, 4–10 min.
- [ ] 4. 🔍 Unificar extensões, conferir MJPEG e TTA, setas e inibição de ociosidade Wayland. CPU cargo test -j4 -p rpv e TELA, 5–12 min. Avisos no desenho aprovado.
- [ ] 5. 🔍 Ajuste de GPU por situação, custo frio e quente, seleção de restauração e preservação do grão em 480p, créditos rápidos. CPU cargo test -p rpv --lib e scripts/phase7-offscreen-guard.py com os testes selecionados, TELA com perfil real. 10–35 min. Sem promover rede sem voto.
- [ ] 6. 🔍 Verificações de modelos, medição de abertura real, atualização em cópias e recuperação. CPU cargo test -j4 -p rpv --lib update e cargo check --target x86_64-pc-windows-gnu -p rpv, 5–15 min. Registrar limites de Windows real separadamente.
- [ ] 7. 🔍 Revisão independente, integração, instalação reversível e aquecimento. CPU cargo build -j4 --release -p rpv --bin rpv, TELA e scripts/warm-shader-cache.sh, 8–25 min. Comparar hashes antes da troca.

## Riscos e decisões

Nova árvore isolada para preservar o trabalho local. Sem treinar modelo por padrão, sem aumentar fila de quadros da GPU e sem rebaixar a instalação. Se a evidência contradizer uma hipótese, atualizar a decisão e conservar os controles. Instalações ou publicações de terceiros ficam fora do escopo.
