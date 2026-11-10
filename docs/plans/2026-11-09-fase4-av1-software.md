# Fase 4 — AV1 por software

Objetivo: decodificar AV1 próprio em CPU, escrito a partir da especificação, primeiro 8 bits 4:2:0 intra e depois inter, filtros, film grain, 10/12 bits e 4:2:2/4:4:4.
Aceite: quadros bit-idênticos ao libdav1d da FFmpeg do sistema em todo o corpus pinado (fora só por motivo nominal), desempenho medido e seleção placa → próprio → ponte no player.

## Contratos

- Crate irmão `rpv-av1sw`, código seguro (`#![forbid(unsafe_code)]`), tipos de `rpv-core`. O parser de `rpv-av1` (OBUs, cabeçalhos, slots físicos 0–8, `reference_slots`, show-existing) é reutilizado sem duplicação nem mudança de eventos. API: `Decoder::new(&StreamInfo) -> Result<Decoder>`, `drain() -> Result<()>` no fim do fluxo, `VideoDecoder` (`flush` = busca/reset). Paralelismo futuro por `set_threads(usize)` com saída idêntica.
- Tabelas normativas geradas da especificação por `crates/rpv-av1sw/tools/gen_tables.py` (spec `AOMediaCodec/av1-spec` commit `5e04f3f`, em `target/specs/av1-spec`): 426 constantes, 214 tabelas, 97 CDFs. Nada copiado de dav1d/libaom; referência só para entender.
- Planos internos em `u16` (8/10/12 bits no mesmo caminho); saída `Yuv420p/422p/444p` em 8 bits ou LE 16 bits para 10/12. Monocromático fica fora (rpv-core não tem formato gray) e retorna Unsupported.
- Limites antes de alocar: dimensão ≤ 16384 e área ≤ 8192×4352; fila de saída ≤ 16 quadros.
- Oráculo: `/usr/bin/ffmpeg` 8.1.3, `-c:v libdav1d -threads 2 -noautoscale -fps_mode passthrough -f framemd5`, nunca o ffmpeg do linuxbrew. Comparação por MD5 de cada quadro nos planos úteis, contagem completa. Teste `cargo test -p rpv-av1sw --test conformance -- --ignored` sobre os 255 vetores pinados em `scripts/conformance.sha256` (fate 11, libaom 244). Relatório por arquivo: igual, diferente, fora (Unsupported, com motivo) ou erro. Erro ou diferente reprovam; `RPV_AV1SW_REQUIRE_EQUAL=N` fixa o mínimo de iguais da etapa. `RPV_AV1SW_EXTRA=<pasta>` acrescenta clipes `.ivf` locais (gerados por `tools/encode_extra.sh` com o libaom do sistema, via guard) comparados com o mesmo oráculo, sem entrar no corpus pinado.
- CPU: toda compilação/teste/oráculo via `python3 /home/pedro/dev/active/rpv/scripts/cpu-proof-guard.py --heavy -- <cmd>` a partir da worktree (arbitragem compartilhada com a main, target exclusivo por checkout). Sem GPU, janela ou gamescope. Exit 75 = cedeu ao timing; reexecutar depois.

## Etapas

- [x] 4.A1 Intra 8 bits 4:2:0 com todos os modos intra (direcionais, filtro de borda, upsample, smooth, Paeth, filter-intra recursivo, CfL, paleta), coeficientes/transformadas (todas as 16 famílias, lossless WHT, qmatrix), segmentação, delta q/lf, e todos os pós-filtros (deblocking, CDEF, superres, loop restoration Wiener/SGR), contextos de CDF por tile e entre quadros. Prova: sweep completo com diferente=0 e erro=0, `allintra` (39 quadros) e os quantizer 8 bits intra-only iguais; clippy -D warnings e fmt.
  Fechada em 2026-11-09 junto com 4.A2 (mesmo sweep, mesmo commit): `allintra` 39 quadros igual nas duas cópias (fate e libaom); todos os quantizer b8 iguais.
- [x] 4.A2 Inter: intrabc, pilha de MVs (spatial/temporal, motion field), todas as interpolações e filtros duais, escala de referência, warped local e global, OBMC, compostos (média, distância, wedge, diff), inter-intra, skip mode, segmentação temporal. Prova: sweep com todos os vetores 8 bits 4:2:0 sem grain iguais (quantizer, size, cdfupdate, mv, mfmv, svc, intra_only/intrabc).
  Fechada em 2026-11-09. Sweep completo dos 255 vetores (`cargo test -p rpv-av1sw -- --include-ignored`, 418 s em debug pelo guard): 249 iguais (700 quadros), 0 diferentes, 0 erros, 6 fora. Iguais: 185 b8 (572 quadros: quantizer 64, size 100, allintra, sizeup/sizedown ivf e mkv, cdfupdate, mv, mfmv, intra_only-intrabc-extreme-dv, svc L1T2/L2T1/L2T2 e variantes) e, de brinde, os 64 quantizer b10 (128 quadros). Fora por nome: `av1-1-b8-23-film_grain-50.ivf` e `av1-1-b10-23-film_grain-50.ivf` (fate e libaom, 4 arquivos, grão é 4.A3) e `av1-1-b8-24-monochrome.ivf`, `av1-1-b10-24-monochrome.ivf` (formato gray inexistente em rpv-core). clippy -D warnings e fmt verdes.
  Cobertura medida (contador temporário, não commitado, no sweep inteiro): o corpus exercita de fato as ferramentas inter raras, em blocos de luma: warp local 41185, warp global 5138, OBMC 86684, wedge 386, diff-weighted 822, distância 2232, média 4934 (8374 compostos no total), inter-intra 12841 (4370 com wedge), referência escalada 27978, intrabc 17050, skip mode 1006, filtro dual com direções diferentes 48605, 264 projeções de motion field.
- [x] 4.A3 Film grain idêntico ao libdav1d (gerador, escalonamento, sobreposição de blocos). Prova: `film_grain` b8 iguais.
  Fechada em 2026-11-09. Grão aplicado numa cópia na saída (a referência fica sem grão), transliteração de 7.18.3. `av1-1-b8-23-film_grain-50.ivf` e `av1-1-b10-23-film_grain-50.ivf` iguais nas cópias fate e libaom (4 arquivos, 40 quadros). Sweep completo: 253 iguais (740 quadros), 0 diferentes, 0 erros, 2 fora (só `av1-1-b8-24-monochrome.ivf` e `av1-1-b10-24-monochrome.ivf`, formato gray); 364 s em debug. clippy -D warnings e fmt verdes.
- [x] 4.A4 10 bits (quantizer b10, film grain b10). Prova: sweep com b10 iguais.
  Fechada em 2026-11-09 sem código novo (os planos em u16 já cobriam): no sweep de 4.A3, os 66 vetores b10 coloridos estão iguais (148 quadros: 64 quantizer e o film_grain-50 nas duas cópias); só `av1-1-b10-24-monochrome.ivf` fica fora, por formato.
- [x] 4.A5 4:4:4/4:2:2 e 12 bits quando houver vetores; monocromático segue fora nominal. Prova: sweep completo com fora restrito a motivos de formato.
  Fechada em 2026-11-09 sem código novo. O corpus pinado não tem 4:4:4, 4:2:2 nem 12 bits, então `tools/encode_extra.sh` gera 11 clipes de 24 quadros com o libaom do sistema (via guard): 4:4:4 8 e 12 bits, 4:2:2 10 bits, 4:2:0 12 bits, grão 4:4:4 10 bits, resize, superres 8 e 10 bits e dois em preset lento. Sweep completo com `RPV_AV1SW_EXTRA` (406 s em debug): 264 iguais (1004 quadros), 0 diferentes, 0 erros; fora só `av1-1-b8-24-monochrome.ivf` e `av1-1-b10-24-monochrome.ivf` (rpv-core não tem formato gray). Os 11 clipes extras ficam em `target/av1-extra` e não entram no corpus pinado.
- [ ] 4.A6 Desempenho: perfil, otimizações sem mudar pixels, threads por tile/quadro com saída idêntica para 1/2/4. Prova: FPS medido em release 1080p8 e 1080p10, igualdade mantida.
  Linha de base em 2026-11-09 (aberta): clipes 1080p de 60 quadros gerados com libsvtav1 em `target/av1-perf` (iguais ao libdav1d em release); `tests/perf.rs` em release, 1 thread, pelo guard: 8 bits 10,04 quadros/s, 10 bits 7,20 quadros/s. Referência libdav1d com 1 thread no mesmo guard: 0,274 s e 0,322 s para os 60 quadros (cerca de 219 e 186 quadros/s).
- [ ] 4.A7 Player: placa → AV1 próprio → ponte, Unsupported troca de backend, busca/flush/EOF. Prova: testes CPU do worker, hashes iguais ao crate, clippy do workspace.

## Riscos

- Um decoder AV1 completo é grande; a etapa 4.A2 sozinha deve passar de uma sessão. Cada etapa fecha só com o sweep inteiro, nunca com prefixo.
- Pós-filtros e CDF são compartilhados por todas as etapas: erro neles aparece como divergência em quase todos os vetores. Manter regressões unitárias para cada correção.
- O oráculo CLI reescala quadros quando o tamanho muda; `-noautoscale` resolve. Vetores de camadas espaciais (svc L2T2) podem sair com mais quadros que o player mostraria; a comparação segue o oráculo.
- Desempenho em modo debug é baixo; o sweep pode levar minutos. Release só quando a correção estiver fixada (overflow checks pegam bugs no debug).

## Decisões

- Transliteração fiel da especificação primeiro, otimização depois (4.A6), porque exatidão é o gate e o texto normativo é a referência auditável.
- Quadros guardados por slot físico do parser (`Arc<RefFrame>` em 16 posições), com CDFs, ids de segmento, MVs salvos e cabeçalho; show-existing usa o mesmo slot.
- Film grain fora até 4.A3: a saída retorna Unsupported quando `apply_grain`, para nunca entregar quadro sem grão como se fosse igual.
