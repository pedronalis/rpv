# Testes CPU e corpus externos

A suíte normal dos crates integrados do DeepSeek não exige `target/fate`, `test-data` previamente gerado nem arquivos de `/media`. FFmpeg/ffprobe, compilador C, pkg-config, libass-devel e as fontes instaladas continuam sendo ferramentas dos oráculos; nenhum decodificador externo entra no produto. Os testes de renderização do ASS usam o libass somente como referência CPU.

Durante uma prova de timing, não rode o workspace nem testes de `rpv`/Vulkan/janela. Use somente os pacotes CPU explícitos, com `quiet-run nice -n 19 cargo test -j 4 -p <crate>`. Não sobrescreva `target/release/rpv` nem `rpv-timing-check`: o supervisor confere os hashes desses arquivos. Para qualquer build release novo use `CARGO_TARGET_DIR=target/fase3-build`.

## Versão dos oráculos

Os testes que chamam a CLI leem `RPV_FFMPEG` e `RPV_FFPROBE` quando definidos
(caminho absoluto ou nome no `PATH`); sem as variáveis, continuam usando
`ffmpeg`/`ffprobe` do `PATH`, como antes. Registre a versão real de cada prova
com `"${RPV_FFMPEG:-ffmpeg}" -version` e `"${RPV_FFPROBE:-ffprobe}" -version`.

| Prova | Oráculo e versão usada no fecho |
| --- | --- |
| FATE AAC, ADTS e fixtures AAC (`rpv-aac --test oracle`) | `/usr/bin/ffmpeg` 8.1.3 e `/home/linuxbrew/.linuxbrew/bin/ffmpeg` 9.0.2, ambos verdes |
| Priming AAC (`rpv-aac --test trim`) | 8.1.3: dois verdes. 9.0.2: iTunSMPB verde; edit-list difere no recorte final, ainda ignorado pelo MP4 nativo. Ver plano fase3/tarefa111. |
| HE-AAC (`he_aac_matches_ffmpeg`) | 22+221: FFmpeg8.1.3 e9.0.2 verdes em repetição local; cinco vetores, pico máximo1,1735e-5. Cinco referênciasISO.s16 com pior1,5LSB. |
| Demais oráculos de linha de comando (`ffmpeg`/`ffprobe`) | `/usr/bin/ffmpeg` e `/usr/bin/ffprobe` 8.1.3, o `PATH` do fecho |
| Oráculos C `pgs-oracle`, `vobsub-oracle` e `dvbsub-oracle` | libavformat/libavcodec/libavutil 8.1.3 instalados |
| Layout e raster ASS contra libass | libass do sistema, a mesma dos testes `layout_libass`/`raster_libass` |

Os vetores HE-AAC (`al_sbr_cm_48_2`, `al_sbr_cm_48_5.1`,
`al_sbr_sr_48_2_fsaac48`, `al_sbr_ps_04_new`, `al_sbr_ps_06_new`) usam o mesmo
oráculo `-f f32le`; cada um tem limites de pico/RMS próprios no teste
`he_aac_matches_ffmpeg`, medidos e justificados no comentário do teste.

O vetor `al22_chCfg0PCE_44.mp4` tem um `height_extension_element` no comentário
do PCE. A FFmpeg 9 lê o layout como `5.1.2(back)` (par frontal de altura) e é a
leitura que o `rpv-aac` segue. A FFmpeg 8 lê o mesmo vetor como `7.1(wide)`,
com o primeiro par frontal em FLC/FRC e o segundo em FL/FR. O teste do `rpv-aac`
detecta o layout que a referência anuncia e, só quando ela diz `7.1(wide)`,
permuta os canais para a ordem antiga antes de comparar; nenhum outro teste ou
caminho do decodificador muda por causa disso.

Reproduzir as duas referências AAC separadamente (os testes de priming geram
arquivos com os mesmos nomes, portanto não executar as duas rodadas em paralelo):

```sh
RPV_FFMPEG=/usr/bin/ffmpeg RPV_FFPROBE=/usr/bin/ffprobe quiet-run nice -n 19 cargo test -j 4 -p rpv-aac --test oracle --test trim -- --include-ignored --nocapture
RPV_FFMPEG=/home/linuxbrew/.linuxbrew/bin/ffmpeg RPV_FFPROBE=/home/linuxbrew/.linuxbrew/bin/ffprobe quiet-run nice -n 19 cargo test -j 4 -p rpv-aac --test oracle -- --include-ignored --nocapture
```

O segundo comando cobre o codec. Acrescentar `--test trim` na referência 9
reproduz a diferença conhecida no recorte final de edit-list; não está verde.

## Inventário dos 19 crates novos

| Crate | Suíte normal | Provas externas opt-in |
| --- | --- | --- |
| rpv-ass | Parser e mutação com `tests/fixtures/sample.ass` | Contagens de episódios reais e mutação longa com extração real |
| rpv-assrender | Fontes/layout/raster sintéticos; amostra árabe versionada em `tests/fixtures/sample.ass`; fuzz curto | Cinco episódios para fontes, caixas e pixels; libass de depuração para caixas internas; integral a cada 0,5 s |
| rpv-pgs | Display sets sintéticos e mutação sintética | Três filmes e mutação longa com corpus extraído |
| rpv-webvtt | Parser, spans e mutação com seeds internos | FATE WebVTT, round-trip WebM e mutação longa |
| rpv-vobsub | SPUs sintéticos, HD/menu contra FFmpeg, mutação sintética | IDX/SUB FATE, pares reais e campanha longa |
| rpv-dvbsub | Pacotes sintéticos de 2/4/8 bits e mutação sintética | FATE DVB e campanha longa |
| rpv-flac | Fixture `tests/data/tiny.flac`, sintéticos e mutação sobre fixture | FATE/reais/Matroska/performance e mutação longa |
| rpv-ogg | Páginas Ogg sintéticas | Quatro testes de abertura/busca/truncamento/CRC sobre FATE e campanha longa |
| rpv-vorbis | Ogg/MKV versionados e mutação | Corpus FATE e álbuns reais |
| rpv-mp3 | Fixture `tests/data/sine.mp3` contra FFmpeg e mutação curta | FATE, arquivos reais, mutação longa |
| rpv-opus | Fixtures e vetores versionados em `tests/data`; timeline, canais, mutações | Métricas espectrais pesadas já ignoradas, referências completas e arquivos reais |
| rpv-aac | Mono/stereo AAC-LC gerados e versionados; cortes Main/LTP/ER AAC LD de `scripts/fetch-aac-family.sh`; SSR, ER AAC LC e dois blocos por quadro ADTS derivados do LC; hashes fixos da saída LC (`pinned`); mutação MP4/ADTS e da família | Testes FATE (mono/stereo, multicanal, HE-AAC v1/v2, ADTS, Main/LTP/LD inteiros) e hashes fixos LC/HE-AAC; episódios reais |
| rpv-ac3 | Sintéticos/header e pacote vazio | FATE AC-3/E-AC-3, quatro testes de containers e arquivos reais |
| rpv-pcm | Layouts sintéticos, raw gerado de seno e containers gerados pelo teste | Mutação longa também pode usar corpus raw local |
| rpv-alac | Fixtures versionadas 20/32 bits, oráculo multicanal gerado pelo teste e mutação curta | Mutação longa também inclui corpus 16/24 bits gerado |
| rpv-ts | PAT/PMT/PES/streams sintéticos | Script TS, FATE, busca/truncamento e campanha longa |
| rpv-avi | RIFF/index/seek sintéticos em memória | Script AVI, FATE packed B-frames e campanhas |
| rpv-ps | MPEG-PS/VOB gerados automaticamente; mutação em `tests/data/tiny.vob` | FATE e VobSub, campanha longa |
| rpv-probe | Headers sintéticos de MPEG vídeo/áudio, ADTS e corte | Exercitado pelos oráculos de `rpv-ts`/`rpv-ps` e pelo `rpv-pktcmp` |

As campanhas curtas usam somente fixtures versionadas ou seeds em memória. As
campanhas longas continuam opt-in (`#[ignore]`) e podem ampliar o corpus com
dados locais. A campanha normal `mutation_fuzz` do `rpv-aac` usa só AAC-LC
versionado. A campanha HE-AAC `he_aac_mutation_fuzz` é separada e ignorada por
padrão; quando invocada, exige `target/fate/aac/al_sbr_ps_06_new.mp4` (SBR+PS),
sem sucesso silencioso se faltar o vetor. Os testes de TS/AVI que exigem geração prévia também são explicitamente ignorados; não contam como passados quando os arquivos estão ausentes.

## Fixtures novas versionadas

AAC Main/LTP/ER AAC LD: a FFmpeg 8 não codifica mais Main nem LTP, então `scripts/fetch-aac-family.sh --fixtures` versiona cortes por cópia de stream dos vetores FATE `am00_88`, `am05_44`, `ap05_48` e `er_ad6000np_44_ep0` e do FLV AAC Main do samples.ffmpeg.org (originais em `test-data/aac-family`, fixados em `scripts/aac-family.sha256`), mais um LC sem TNS que o teste de ER AAC LC converte. Todos ficam no limite do LC (pico < 2e-6, RMS < 2e-7).

AAC: tons de 5.120 amostras, mono 44,1 kHz e stereo 48 kHz. Desativar edit list e terminar no limite de bloco evita confundir o oráculo do codec com descarte final do container. Os dois PCM decodificados são comparados integralmente com FFmpeg, mesma contagem, pico < 2e-6 e RMS < 2e-7.

```sh
quiet-run nice -n 19 ffmpeg -v error -y -f lavfi -i sine=frequency=997:sample_rate=44100 -af atrim=end_sample=5120 -ac 1 -c:a aac -b:a 64k -threads 4 -use_editlist 0 crates/rpv-aac/tests/data/mono.m4a
quiet-run nice -n 19 ffmpeg -v error -y -f lavfi -i sine=frequency=440:sample_rate=48000 -af atrim=end_sample=5120 -ac 2 -c:a aac -b:a 96k -threads 4 -use_editlist 0 crates/rpv-aac/tests/data/stereo.m4a
quiet-run nice -n 19 ffmpeg -v error -y -i crates/rpv-aac/tests/data/mono.m4a -c copy -threads 4 -f adts crates/rpv-aac/tests/data/mono.aac
quiet-run nice -n 19 ffmpeg -v error -y -filter_threads 1 -f lavfi -i testsrc2=size=256x144:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 0.24 -c:v mpeg2video -threads 2 -q:v 5 -c:a ac3 -b:a 192k -f vob crates/rpv-ps/tests/data/tiny.vob
```

A amostra ASS de 562 bytes é o mesmo texto sintético árabe usado pelo dsh desde a fase 1, agora versionado no crate do renderer. Não copiar episódios/fontes anexadas do acervo para o Git. Os arquivos Opus já integrados pelo dsh são preservados; o limite aproximado de 1 MB vale para as fixtures adicionadas nesta integração.

## Preparar e executar provas externas

Comandos a partir da raiz, somente quando a prova de timing terminar. Os downloads são opcionais e não fazem parte de `cargo test`.

```sh
mkdir -p target/fate
# Cada diretório contém as referências públicas consumidas pelos testes.
for corpus in aac ac3 eac3 sub ogg vorbis mp3-conformance lossless-audio audio-reference mpegts mpegps mpeg2 avi; do
    mkdir -p "target/fate/$corpus"
    nice -n 19 rsync -rt "rsync://fate-suite.ffmpeg.org/fate-suite/$corpus/" "target/fate/$corpus/"
done
quiet-run nice -n 19 sh scripts/generate-ts.sh
quiet-run nice -n 19 sh scripts/generate-avi.sh
quiet-run nice -n 19 cargo test -j 4 -p rpv-aac --test oracle -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-webvtt --test oracle -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-vobsub --test fate_vobsub -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-dvbsub --test dvbsub_fate -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-ogg --test ogg-open -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-ac3 --test fate --test containers -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-ts -p rpv-avi -p rpv-ps --test oracle -- --ignored --nocapture
```

Nos testes reais, a lista de caminhos de leitura está nos respectivos `tests/real*.rs`, `pgs_movies.rs`, `layout_libass.rs` e `raster_libass.rs`. Conferir que os arquivos existem antes de executar: os testes legados podem anunciar skip quando o acervo falta. `/media` permanece somente leitura.

```sh
quiet-run nice -n 19 cargo test -j 4 -p rpv-ass --test real_episodes -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-pgs --test pgs_movies -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-vobsub --test real_vobsub -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-assrender --test real_font_selection -- --ignored --nocapture
quiet-run nice -n 19 cargo test -j 4 -p rpv-assrender --test layout_libass real_anime_ink_boxes_match_libass -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build quiet-run nice -n 19 cargo test -j 4 --release -p rpv-assrender --test raster_libass -- --ignored --nocapture --exact real_episodes_match_libass
```

Para campanhas longas: `RPV_FUZZ_SECS=600 CARGO_TARGET_DIR=target/fase3-build quiet-run nice -n 19 cargo test -j 4 --release -p <crate> --test mutation mutation_campaign -- --ignored --nocapture`. AAC normal usa `mutation_fuzz` sem `--ignored`; HE-AAC usa campanha separada `he_aac_mutation_fuzz -- --ignored --nocapture` (mesmo `RPV_FUZZ_SECS`, semente `0x5250564141433032`, arquivo `target/fate/aac/al_sbr_ps_06_new.mp4` obrigatório); ASS/WebVTT/PGS/VobSub/DVB usam o nome documentado no próprio teste. Não rodar todas as campanhas simultaneamente. Libass de depuração: seguir `build_patched_oracle()` em `layout_libass.rs`; os dois testes de caixas internas não dependem só do libass instalado.

Os oráculos AAC aceitam `RPV_FFMPEG`/`RPV_FFPROBE` e passaram com FFmpeg 8.1.3 e 9.0.2. A tarefa111 já está integrada: o vetor al22/PCE é comparado na ordem correspondente à versão do oráculo. Para priming, continua a diferença de recorte final da edit-list na FFmpeg9, registrada na tabela acima.

Provas de desempenho e priming do áudio (tarefa 19), sempre release e um núcleo. Os testes de desempenho leem os pacotes para a memória antes de cronometrar; os de trim geram os MP4 sob `target/19-audio/` e precisam de FFmpeg/ffprobe.

```sh
CARGO_TARGET_DIR=target/fase3-build PATH=/usr/bin:$PATH RPV_AAC_BENCH=/caminho/episodio.mkv quiet-run nice -n 19 cargo test -j 4 -p rpv-aac --release --test performance -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build PATH=/usr/bin:$PATH RPV_VORBIS_BENCH=/caminho/faixa.ogg quiet-run nice -n 19 cargo test -j 4 -p rpv-vorbis --release --test performance -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build PATH=/usr/bin:$PATH RPV_OPUS_BENCH=/caminho/faixa.opus quiet-run nice -n 19 cargo test -j 4 -p rpv-opus --release --test performance -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build PATH=/usr/bin:$PATH RPV_AC3_BENCH=/caminho/episodio.mkv quiet-run nice -n 19 cargo test -j 4 -p rpv-ac3 --release --test performance -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build PATH=/usr/bin:$PATH quiet-run nice -n 19 cargo test -j 4 -p rpv-aac --release --test trim -- --ignored --nocapture
```

## Manifesto das fixtures adicionadas

| Arquivo | Bytes | SHA-256 |
| --- | ---: | --- |
| `crates/rpv-aac/tests/data/mono.m4a` | 2030 | `4d8b5254329bba6113f8ffb4b7fbf74843fd209b38e3a846a61370fb453835e3` |
| `crates/rpv-aac/tests/data/stereo.m4a` | 2241 | `e7be2dc033980dff5cd67f692ffcca84a12001bd36f74752c121cf4c15cc54b1` |
| `crates/rpv-aac/tests/data/mono.aac` | 1286 | `1cb7a9df12b0079b2c2346c5589a3de3318fa0136023323baca4f0ecd44c73af` |
| `crates/rpv-assrender/tests/fixtures/sample.ass` | 562 | `0e49a835c4e1f9548e69c6b05ba919260bac57739b7c03c8938fa89c5e56b6e1` |
| `crates/rpv-ps/tests/data/tiny.vob` | 30720 | `74fff2ddd06c9ef47be2eae2c8e1d02f75167534bc60bea51470c1c08cc63f23` |

## ASF e FLV (ancestralidade da tarefa 18)

Os oráculos e o mutation smoke leem `test-data/flv-asf`, `target/fate/{asf,flv}` e um WMV real. São opt-in, sem silêncio por corpus ausente na suíte normal. Os testes sintéticos internos continuam normais. Preparação: `nice -n 19 bash scripts/generate-flv-asf.sh`; execução: `quiet-run nice -n 19 cargo test -j 4 -p rpv-asf -p rpv-flv --test oracle -- --ignored`. As campanhas de 600 s são separadas do smoke pelo nome do teste.

### Phase 3.8 subtitle ink (CPU only)

`subtitle_ink` uses the three real episode paths in its source, the system `libass` development package and a C compiler. Normal tests use a synthetic ink metric only. The external probe retains original Matroska ASS bytes, ReadOrder and millisecond timing; renders at the player's video area on a 2560×1440 output; and checks every event's start/end ±1 ms, midpoint, FX thirds and a 500 ms grid. It reports sampled ink differences, without treating a diagnostic run as visual conformance.

```sh
RPV_INK_OUTPUT="$PWD/target/phase3-8/ink-final" CARGO_TARGET_DIR=target/fase3-build PATH=/usr/bin:$PATH quiet-run nice -n 19 taskset -c 0-3 cargo test --release -j 4 -p rpv --test subtitle_ink -- --include-ignored --nocapture
```

The AddressSanitizer guard additionally needs `clang` and its ASan runtime. It supplies a 1×2 mask with stride 8 and only 9 allocated bytes, exercising the shared oracle serializer's unpadded final row. `RPV_INK_EPISODE=bokurano18 RPV_INK_CAPTURE_MS=1315500` narrows a diagnostic run and exports that instant in addition to the worst frame. Accepted episode names are `bokurano18`, `guin14` and `orangetown03`. Artifacts include original chunks, fonts, per-instant CSV and PPM previews; they stay under ignored `target/`.

### DTS core (task 23)

The normal suite uses only `crates/rpv-dts/tests/data/surround.dts` (6,144 bytes), generated here with FFmpeg 8.1.3. It exercises a six-channel core, concatenated PTS, little-endian decoding and deterministic mutations. It does not inspect FATE or `/media`; a file-access trace verifies that separation. The 14-bit repacking test is synthetic.

Fixture generation (run only when deliberately replacing it):

```sh
quiet-run nice -n 19 /usr/bin/ffmpeg -hide_banner -loglevel error -threads 2 -f lavfi -i 'aevalsrc=sin(440*2*PI*t)|sin(550*2*PI*t)|sin(660*2*PI*t)|sin(80*2*PI*t)|sin(770*2*PI*t)|sin(880*2*PI*t):s=48000:d=0.06:c=5.1' -c:a dca -strict -2 -b:a 768k -f dts crates/rpv-dts/tests/data/surround.dts
```

The five external oracles are explicitly ignored; an opted-in test fails if its input or oracle is absent. FATE inputs: `target/fate/dts/{dts_es.dts,dtsx_7.1.4_24bit.dts,master_audio_7.1_24bit.dts,dts.ts}`. The fifth input is the Shaun of the Dead remux path in `tests/fate.rs`, track 3, first 5,625 complete audio frames (60 seconds at 48 kHz). FFmpeg uses `-frames:a 5625`, not a timestamp cut: Matroska rounds the last packet to 59.990 s and `-t 60` clips 32 samples per channel. All five comparisons require exactly equal sample counts and finite values on both sides; the remux compares 17,280,000 interleaved samples. Here the local corpus is shared read-only from the approved DeepSeek checkout:

```sh
mkdir -p target/fate
ln -s "$HOME/dev/worktrees/rpv-dsh/target/fate/dts" target/fate/dts
CARGO_TARGET_DIR=target/fase3-build RPV_FFMPEG=/usr/bin/ffmpeg quiet-run nice -n 19 cargo test -j 4 -p rpv-dts --test fate -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build RPV_FUZZ_SECS=600 quiet-run nice -n 19 cargo test -j 4 -p rpv-dts --test fuzz external_mutation_fuzz -- --ignored --nocapture
```

The external fuzz is separate from the normal fixture-only fuzz. FFmpeg float references are cached under `target/dts-oracle`; preserve or rename that directory before deliberately regenerating references. Those five oracles validate only the backward-compatible core. Task 25 adds the lossless and channel-extension proofs described below.

Fixture SHA-256: `01830915398acab7bc86dcefb731dfe79c36137ce2288fc0e9157ddd37a4eaeb`.


## DTS-HD MA, XCh e XXCH — tarefas 25 e 251

Integrado do commit aprovado `69fef1d6701e8aa74ca14e203d00e080e53a2490`. O caminho XLL fornece PCM inteiro de 16/24 bits; a API de áudio converte para f32. Isso ainda não conecta o codec ao player, cuja integração fica depois da 3.8.

Na integração histórica da tarefa 25, a suíte normal autocontida teve 18 testes aprovados e 20 externos ignorados explicitamente. Usa somente a fixture DTS gerada já versionada (6.144 bytes); o trace `target/phase3-8/dts25-normal-final-files.log` não consulta FATE nem `/media`. Cobre também construção/decodificação em thread de 2 MiB, descarte da representação PCM não consumida, rollback de pacote com segundo AU inválido e preservação de saídas anteriores pendentes. Os casos de erro foram reproduzidos em vermelho→verde. Arrays grandes são alocados diretamente no heap, sem aumentar a pilha das threads; a aritmética de decodificação aprovada permanece intacta.

Os novos oráculos `core_ext` e `xll` são opt-in; falta de arquivo ou FFmpeg é falha. Referências são regeneradas a cada execução com `RPV_FFMPEG`, sem reaproveitar cache por nome. Todas as comparações exigem comprimento exato; o caminho float exige amostras finitas e o XLL exige profundidade constante. O remux Shaun of the Dead usa faixa 3, 5.625 quadros completos (17.280.000 amostras intercaladas, 6 canais, 48 kHz, 60 s), com `-frames:a 5625` no gabarito para evitar o corte por arredondamento de PTS do Matroska.

Prova histórica de integração da tarefa 25: 15 oráculos passaram, incluindo os cinco anteriores do núcleo. Os sete novos XLL (seis vetores e remux) tiveram diferença inteira zero; `master_audio_7.1_24bit` comparou 1.172 quadros/4.800.512 amostras/8 canais/48 kHz. Os três XCh/XXCH tiveram pico máximo 5,96e-7, limite 2e-6. Logs: `/tmp/quiet-run-h5lhijst.log` (oráculos), `/tmp/quiet-run-5aagkj8k.log` (normal). Clippy workspace/all-targets/-D warnings e fmt verdes.

Para repetir todos os oráculos aprovados (incluindo a tarefa 251), com dados FATE em `target/fate/dts` e o remux no caminho definido no teste:

```sh
CARGO_TARGET_DIR=target/fase3-build RUST_TEST_THREADS=4 RPV_FFMPEG=/usr/bin/ffmpeg \
quiet-run nice -n 19 taskset -c 0-3 \
python3 -c 'import os,sys; os.setpriority(os.PRIO_PROCESS,0,19); os.execvp(sys.argv[1],sys.argv[1:])' \
cargo test -j 4 --release -p rpv-dts --test core_ext --test xll --test fate -- \
  --ignored --nocapture
```

**Tarefa 251 integrada (07/11):** importação isolada do commit aprovado `f016b8be69cece6694f98d0fe86ce9df5e1ea226`, por cherry-pick para excluir o ancestral MPEG-2 parcial `bd15386`. As quatro lacunas acima foram reproduzidas no código anterior (`/tmp/quiet-run-xkwphfy0.log`) e agora passam: três channel sets e 192 kHz com diferença inteira zero; X96 5.1/7.1 com pico 4,77e-7/6,26e-7, limite fixo 2e-6. Nova execução final: 20 testes externos passaram (`/tmp/quiet-run-jt2sqd_4.log`), incluindo os nove XLL e o remux de 60 s bit-idênticos.

A revisão independente encontrou histórico LFE preservado no novo caminho X96 após busca. O teste real `x96_after_flush_matches_a_fresh_decoder` falhou antes da correção (primeira amostra LFE -0,08626115 contra zero) e passou após limpar modo/histórico float no flush; compara todo o PCM, com comprimento exato. Os reforços locais de heap, filas e rollback foram preservados.

A suíte normal permanece autocontida: 18 testes passaram e 21 externos opt-in; `target/phase3-8/dts251-normal-files.log` sem leitura de FATE ou `/media`. Os quatro antigos testes de lacuna continuam `#[ignore]` somente por dependerem de corpus externo, com motivo atualizado; não são lacunas de suporte. Clippy workspace/all-targets/-D warnings e fmt verdes; log final normal/lint/formato `/tmp/quiet-run-9tbgtx8v.log`. Fuzz normal de 5 s sobre fixture do núcleo, sem pânico; não é uma campanha nova de fuzz XLL de 600 s. A ligação do áudio no player continua posterior à 3.8.

## TrueHD/MLP — tarefa 24

A suíte normal `rpv-truehd` usa as duas fixtures geradas e versionadas em `crates/rpv-truehd/tests/data/` (13.472 bytes no total). API, timestamps, escala, flush e fuzz curto não consultam FATE nem `/media`; o oráculo normal compara as duas fixtures integralmente com FFmpeg. Comandos de geração e SHA-256 no README da pasta. A decodificação corresponde à apresentação PCM até 7.1; renderização de objetos Atmos não faz parte deste núcleo.

Os testes externos são explicitamente ignorados. Para repetir as provas CPU, com `CARGO_TARGET_DIR=target/fase3-build`, `RPV_FFMPEG=/usr/bin/ffmpeg`, `RUST_TEST_THREADS=4`, `quiet-run`, NI19 absoluto, afinidade0–3 e `-j4`:

```sh
cargo test -j 4 --release -p rpv-truehd --test oracle -- --ignored --nocapture
cargo test -j 4 --release -p rpv-truehd --test remux -- --ignored --nocapture
RPV_FUZZ_SECS=600 cargo test -j 4 --release -p rpv-truehd --test fuzz external_mutation_campaign -- --ignored --nocapture
```

Entradas externas obrigatórias: `target/fate/truehd/atmos.thd`, `target/fate/lossless-audio/luckynight-partial.mlp`, `target/truehd-real-60s.thd` e o remux somente leitura `/media/SSD/Filmes/Dragonslayer.1981.1080p.BluRay.Remux.AVC.TrueHD.7.1.Atmos-oldtime.Dual-CM.mkv`. Aqui os três primeiros são referências por symlink ao clone DSH, usados apenas para leitura. O remux raw foi extraído pelo DSH com `ffmpeg -ss 300 -t 60 -i <remux> -map 0:3 -c:a copy -f truehd target/truehd-real-60s.thd`. O oráculo raw exige oito canais e pelo menos60s de PCM, além da igualdade exata; o teste MKV exige60s desde o início e compara a mesma janela bruta contra FFmpeg.

O fuzz usa semente `0x5250565448443234`, valida que cada seed decodifica PCM e aquece o prefixo de major sync antes de mutar minor AUs. A operação de reparo escreve o comprimento nos12bits baixos, preservando os4bits altos; limita a8190bytes e tamanho par. O log inclui contagem por fonte e rejeita corpus vazio/ilegível. O teste normal usa só as duas fixtures; a campanha externa exige os três arquivos, sem omitir fontes ausentes.


## VP8 por software — tarefa 50

Integrado do commit aprovado `bb1e7add892695a365486020fd7671c58e2107e2`, do clone `~/dev/worktrees/rpv-dsh2`, branch `dsh2/video-vp`. Nenhuma ligação no player; a rota por software sai da ponte em uma etapa posterior.

A suíte normal usa a fixture gerada e versionada `crates/rpv-vp8/tests/data/tiny.ivf` (1.987 bytes, quatro quadros, 65×49, YUV420). Os quatro framemd5 são literais da FFmpeg, com contagem, PTS e dimensões verificadas; smoke de mutação usa apenas essa fixture. O manifesto FATE é só metadado versionado, sem payload externo. Seis testes passaram e sete externos ficaram ignorados explicitamente; strace `target/phase3-8/vp8-normal-final-files.log` não acessa `target/vp8fate`, WebM externo ou `/media`. Geração, SHA e hashes de referência no README da fixture.

A integração corrigiu `flush`, que era vazio: agora descarta saída pendente, referências, estado de segmentação/entropia e exige novo keyframe. Teste real reproduziu o quadro pré-busca sobrevivendo no antigo e passou após reset, incluindo rejeição do interframe e recuperação pelo keyframe. Não alteramos a aritmética da decodificação aprovada.

Oráculos opt-in falham com dados ausentes; não há retorno silencioso. `tests/data/fate-manifest.tsv` fixa nome, MD5 de todos os bytes, quantidade de pacotes e quadros mostrados de cada um dos 17 vetores. O gate exige cada contagem e o total de 844; não basta haver 17 arquivos. Regressão com 17 cópias da fixture sob os nomes esperados foi aceita pelo gate antigo e rejeitada pelo novo. O fuzzer externo e demais consumidores compartilham essa validação.

Prova final repetida aqui: 17 vetores/844 quadros com framemd5 igual e zero diferentes; WebM externo do clone, mais 120 quadros iguais (`/tmp/quiet-run-gbmgpgb2.log`). Suíte normal final: `/tmp/quiet-run-a5ex5drr.log`. Clippy workspace/all-targets/-D warnings e fmt verdes. Somente CPU, prioridade NI19 absoluta, afinidade 0–3 e j4, durante a tentativa 4 da prova GPU da fase 2; nenhuma GPU ou janela concorrente foi iniciada.

Corpus disponível localmente por links somente para leitura dos testes (criar apenas se os destinos ainda não existirem):

```sh
ln -s "$HOME/dev/worktrees/rpv-dsh2/target/vp8fate" target/vp8fate
ln -s "$HOME/dev/worktrees/rpv-dsh2/target/vp8-720p.webm" target/vp8-720p.webm
CARGO_TARGET_DIR=target/fase3-build RUST_TEST_THREADS=4 RPV_FFMPEG=/usr/bin/ffmpeg \
quiet-run nice -n 19 taskset -c 0-3 \
python3 -c 'import os,sys; os.setpriority(os.PRIO_PROCESS,0,19); os.execvp(sys.argv[1],sys.argv[1:])' \
cargo test -j 4 --release -p rpv-vp8 --test conformance --test webm -- --ignored --nocapture
```

Fuzz de integração repetido: 1.100 mutações/3 s, 17 fontes, semente `0x5eed1234abcd0001`, zero pânicos (`/tmp/quiet-run-s89ag9k_.log`). A campanha de 600 s aprovada pelo orquestrador está em `~/dev/worktrees/rpv-dsh2/target/fuzz2.log`: 17.393 mutações/600,15 s, zero pânicos; não foi repetida nesta integração. Para uma nova campanha, usar o mesmo launcher e `RPV_FUZZ_SECS=600 cargo test -j 4 --release -p rpv-vp8 --test mutation mutation_fuzz -- --ignored --nocapture`. Medições opcionais de throughput continuam ignoradas e exigem seus dados; não há alegação nova de desempenho em tempo real.


## MPEG-1/2 vídeo — tarefas 26 e 261

Merge fixado no commit aprovado `22345d854c8aeb0061b480d24e4b6e76d3e280f7`, incluindo `bd15386`; sem ligação no player. Os conflitos dos dois testes DTS foram resolvidos preservando a versão local integral, inclusive a regressão de busca da tarefa 251. Nenhum delta DTS permaneceu.

Prova final local: nove FATE/444 quadros e amostra entrelaçada de 60 s/1.501 quadros com framemd5 igual, zero diferentes. O manifesto versionado fixa nome, SHA-256 completo e contagem por vetor. O arquivo `target/il60.m2v` tem SHA `b88010477c9554909dbea35612c738ec7d3756c10020174d225b6e6d6ba5df91`; foi gerado pelo DSH de um DVD rip real (720×480, `-flags +ilme+ildct -top 1`), e sua referência é regenerada pela FFmpeg a cada execução. Aqui ambos os caminhos externos são symlinks de leitura ao clone DSH.

A suíte normal autocontida tem 22 testes verdes e dois externos opt-in; fixtures e comandos em `crates/rpv-mpeg2v/tests/data/README.md`, abaixo de 1 MiB por crate. As novas fixtures locais cobrem MPEG-1 I/P/B (quatro quadros exatos) e MPEG-2 de 16×2816 (um quadro exato, extensões verticais de slice). Trace `target/phase3-8/mpeg2v-normal-files.log` não lê FATE nem `/media`. Regressão DTS normal: mais 18 testes verdes. Log final com os dois oráculos, normal, Clippy workspace/all-targets/-D warnings e fmt: `/tmp/quiet-run-dkiy4bol.log`.

Correções de integração, com regressões que falharam antes e passaram depois:

- `VideoDecoder::flush` descarta saída e referências e permite novo keyframe; EOF usa `Decoder::drain() -> Result<()>`, idempotente. Todos os chamadores EOF do crate foram ajustados; envio após drain retorna erro até reset.
- Entrada retida limitada a 64 MiB/65.536 marcadores; lixo consumido é compactado mesmo sem start code. Saída limitada a 64 MiB de pixels e 64 quadros, incluindo quadros mínimos; exceder o limite retorna erro e permite recuperação. A compactação preserva o PTS que cobre os bytes retidos (mutação vermelha em `/tmp/quiet-run-n1ecbe_0.log`).
- Todas as referências, campo pendente e cache de quadros conferem geometria/croma antes de reutilizar. Troca 4:2:0→4:2:2 não causa pânico. Croma 0/3 retorna `Unsupported`; o suporte continua 4:2:0/4:2:2.
- `picture_structure=0` é descartado nos dois parsers de extensão; soma/escala DC verificadas não estouram em dados hostis. `sequence_dimensions` respeita prefixos antes do start code.
- MPEG-1 intra usa escape de oito bits com extensão, e não aplica controle de mismatch de MPEG-2. A fixture falhou antes da correção e passou integralmente depois. A extensão vertical de slice MPEG-2 é lida antes do qscale e usa a altura codificada; a fixture alta também foi vermelho→verde.
- O gate antigo aceitava corpus vazio, nove arquivos substituídos e erro da FFmpeg. Regressões comprovaram esses falsos positivos; agora faltas, identidade, contagem e diferenças falham explicitamente.

Revisão independente final sem bloqueadores. Fuzz local normal: três segundos sobre fixture sintética, sem pânico; a campanha de 600 s/14.221.083 mutações é histórica do clone aprovado (`target/mpeg2v-fuzz-600-final.log`), não foi repetida após os reforços locais. Os 13,5× em 720×576 são a medição aprovada pelo orquestrador, não nova medição de integração. Não representam desempenho 4K nem a integração do vídeo por software no player.

Para repetir os oráculos, prepare os arquivos com a identidade documentada e execute somente CPU:

```sh
CARGO_TARGET_DIR=target/fase3-build RUST_TEST_THREADS=4 RPV_FFMPEG=/usr/bin/ffmpeg \
quiet-run nice -n 19 taskset -c 0-3 \
python3 -c 'import os,sys; os.setpriority(os.PRIO_PROCESS,0,19); os.execvp(sys.argv[1],sys.argv[1:])' \
cargo test -j 4 --release -p rpv-mpeg2v --test framemd5 -- --ignored --nocapture
```


## Preparação Windows — tarefa 27

Merge fixado em `4d4e75e17247653e58901046548522041ea154f5`. `cargo check --workspace --all-targets --target x86_64-pc-windows-gnu` e Clippy-Dwarnings no mesmo alvo passaram. Inicialmente a prova falhou ao compilar o teste gráfico Wayland adicionado na 3.8; cfg Unix no teste corrigiu a incompatibilidade, preservando o teste Linux. Nada foi executado no Windows.

Linux: 144 testes CPU passaram (111 do player selecionados por lib/formatos/worker/playback/checker; 29 de texto; quatro de ponte), Clippy workspace/all-targets/-D warnings e fmt verdes, log final `/tmp/quiet-run-8lmc6m9f.log`. O trace `target/phase3-8/windows27-linux-cpu-files.log` não abre `/dev/dri` ou `/dev/nvidia`; nenhum teste gráfico/Vulkan ou suíte workspace foi executado. A fonte FFmpeg movida para `rpv-bridge/src/ffmpeg.rs` é byte-idêntica à ponte Linux anterior. DTS, MPEG-2 e o interior do worker/render de legendas permanecem intactos.

Duas regressões adicionais da revisão independente: o stub retornava hash vazio, permitindo sucesso falso no verificador de vídeo; agora falha explicitamente e o join do worker converte a falha em erro do CLI. O catálogo descartava caminho de fonte com quatro espaços consecutivos; o parser portátil preserva o valor integral. Ambos os testes foram vermelhos antes (`/tmp/quiet-run-yi1js0i1.log`) e verdes depois. Revisão final sem bloqueadores.

A ponte Windows continua sendo stub aprovado: construtores retornam `Unsupported`, e não há checksum de oráculo sem a ponte. Não equivale a player funcional, link com bibliotecas FFmpeg Windows, áudio WASAPI ou prova gráfica real. Essas provas continuam na fase 8. O novo caminho de fontes/registro só teve parsing testado em Linux e compilação cruzada; ainda falta execução nativa.

Todos os comandos de build/test usaram `CARGO_TARGET_DIR=target/fase3-build`, `quiet-run`, NI19 absoluto, afinidade0–3 e `-j4`. Compilação cruzada usa o target já instalado; não houve instalação nem push.


## Histórico: Theora/VP3, ProRes, DNxHD/DNxHR, MPEG-4 Part 2 e VC-1 progressivo

Importação fixada em `589d474788cdaa9135334bc5b51926dc5f1c4f45`, sem ligação no player. Inclui as entregas aprovadas até DNxHD; não inclui a continuação entrelaçada do VC-1. O VP8 já estava integrado separadamente. Fixtures normais geradas aqui, todas abaixo de 1 MiB por crate; identidade e restauração nos READMEs de `tests/data`. Os três MOV DNxHD grandes ficam só em `target/native-video-fixtures/dnxhd`, restauráveis do commit aprovado. Os blobs históricos do ancestral não são reescritos.

Suíte normal dos cinco crates: 59 testes passaram, zero falhas; 21 testes externos opt-in. O normal Theora e os testes VC-1 que liam FATE foram separados do corpus externo. Gates externos exigem manifesto SHA-256 não vazio e arquivos com identidade exata; saída parcial/erro/saída vazia da FFmpeg falham, com regressões específicas. Nenhum retorno silencioso por corpus ausente.

Provas locais: Theora/VP3 3 arquivos/132 quadros; ProRes 8/15; VC-1 6/184 (4 Advanced/135 e 2 WMV3/49), todos exatos. DNxHD: 9 FATE e 9 fixtures locais/17 quadros, mais paridade entrelaçada; MPEG4v: 6 FATE/657 quadros, Xvid20 e prefixo real AVI de 3.000/3.000 quadros, exatos. MPEG4v usa a referência C portátil (`-cpuflags 0`/IDCT simples), conforme a entrega aprovada; não é igualdade prometida com toda variante SIMD. Os quatro FATE MPEG4v sem suporte são explicitados no teste. VC-1 entrelaçado continua fora.

Correções de integração com vermelho→verde: flush descarta filas/referências; EOF MPEG4v usa `drain`, inclusive todos os consumidores; cabeçalho Theora é transacional e invalida tabelas derivadas mesmo com QI igual; pacote Theora vazio repete referência sem publicar quadro duplicado. Filas ProRes/DNxHD têm teto de quatro quadros e 64 MiB, testados separadamente. MPEG4v limita entrada/saída e preserva fila/tempo/referências ao recusar pacote; referências entre I/P/B e VOL repetido foram corrigidas, com cinco hashes literais da fixture local. DNxHD recusa zero macroblock rows antes de divisão; VC-1 confere dimensões e planos de referência antes de indexar. O helper AVI respeita o prefixo exato sem quadro extra.

Revisão independente final sem bloqueadores nos deltas de contratos, filas e testes. A aritmética completa dos codecs tem a revisão/oráculos históricos do Claude; esta revisão não é nova auditoria de todos os pixels. Não foi repetida campanha longa de fuzz.

Para repetir os gates externos, corpus somente leitura em `target/fate/{vp3,prores,dnxhd,mpeg4,vc1}` com os manifests versionados, mais o AVI real no caminho do teste:

```sh
CARGO_TARGET_DIR=target/fase3-build RUST_TEST_THREADS=4 PATH=/usr/bin:$PATH \
quiet-run nice -n 19 taskset -c 0-3 cargo test --release -j 4 \
  -p rpv-theora -p rpv-prores -p rpv-dnxhd -p rpv-vc1 --test conformance -- --ignored --nocapture
CARGO_TARGET_DIR=target/fase3-build RUST_TEST_THREADS=4 PATH=/usr/bin:$PATH \
quiet-run nice -n 19 taskset -c 0-3 cargo test --release -j 4 \
  -p rpv-mpeg4v --test framemd5 -- --ignored --nocapture
```


## VP9 por software — perfil 0–3 aprovado até 82dd6da

Merge fixado em `82dd6da411998eab3b575a613b264bf25590e9c2`, sem a tarefa53 de desempenho e sem ligação no player. Conflito em PixelFormat resolvido pela união dos formatos YUV12/440 e GBR10/12 já aprovados. VP8 permanece no commit aprovado anterior.

Normal VP8+VP9: 15 testes passaram/11 externos opt-in; apenas a fixture VP9 gerada localmente de512×144/quatro quadros/duas colunas de tiles, hashes literais da FFmpeg e dados pequenos do VP8. README com geração/SHA. O trace `target/phase3-8/vp9-normal-files.log` não lê FATE, test-data/conformance, /media ou dispositivos GPU. O teste normal que dependia de FATE foi separado como opt-in, mantendo a comparação um/quatro workers na fixture pequena.

Correções com vermelho→verde: flush descarta filas/parser/referências/contextos e preserva workers; saída limitada a16quadros/128MiB, com teste independente do teto por bytes. Se o limite falha no meio de um superframe, a saída parcial é descartada e todas as referências são reiniciadas juntas, preservando a fila anterior. Repro de15quadros+superframe2 retornava16após erro, agora15; novo keyframe recupera. O limite de entrada64MiB já pertence ao parser compartilhado, confirmado pelo teste; não duplicado no decoder. Revisão independente final sem bloqueadores.

Gate de integração:592vetores conferidos por SHA-256 contra `scripts/conformance.sha256`, até dois quadros de cada vetor, zero diferentes/fora/erros. É prefixo de integração, não nova prova integral dos~173mil quadros. As provas integrais575/575perfil0 e17/17perfis1–3 são as revisadas pelo Claude no clone. O oráculo C/libavcodec retém a dimensão real por quadro em resize/SVC e fixa a implementação C (uma diferença SIMD/C da própria FFmpeg está documentada no fonte). Filtro vazio, corpus substituído, hashes vazios e erro do oráculo falham.

```sh
CARGO_TARGET_DIR=target/fase3-build RUST_TEST_THREADS=4 PATH=/usr/bin:$PATH \
RPV_CONFORMANCE_MAX=2 RPV_THREADS=4 quiet-run nice -n 19 taskset -c 0-3 \
  cargo test --release -j 4 -p rpv-vp9sw --test conformance -- --ignored --nocapture
```

Omitir `RPV_CONFORMANCE_MAX` compara cada arquivo integralmente. `RPV_CONFORMANCE_FILTER` restringe nomes explicitamente; a contagem final exige todos os vetores selecionados e nunca aceita seleção vazia. Desempenho4K10bits2,4q/s/8threads é a medição histórica aprovada, insuficiente para tempo real; não habilitar no player por esta importação. Fuzz longo não repetido nesta integração.

## Player: native audio and containers (08/11)

Normal CPU regressions use versioned synthetic data, including priming, padding,
per-frame speaker positions, limits, recovery, MP4 edit end and track/seek controls.
Fixture provenance and hashes: `crates/rpv/tests/fixtures/audio/README.md`.

Short PCM oracles (17 cases, requires system FFmpeg):

```sh
PATH=/usr/bin:$PATH CARGO_TARGET_DIR=target/fase3-build quiet-run python3 -c 'import os; os.setpriority(os.PRIO_PROCESS,0,19); os.sched_setaffinity(0,{0,1,2,3}); os.execvp("cargo",["cargo","test","-j","4","-p","rpv","--lib","playback_audio::tests","--","--include-ignored","--nocapture"])'
```

The whole-file PCM oracle streams both outputs without retaining an episode in
memory. Set an **absolute** `RPV_AUDIO_FILE`; `RPV_AUDIO_ORDINAL` is the zero-based
audio ordinal, not the container stream id. It checks lengths, finite samples,
monotonic PTS, native backend and the existing per-codec peak/RMS/relative limits.
It does not open Vulkan, a window or an audio device, and does not prove timing.

```sh
RPV_AUDIO_FILE=/absolute/episode.mkv RPV_AUDIO_ORDINAL=0 PATH=/usr/bin:$PATH CARGO_TARGET_DIR=target/fase3-build quiet-run python3 -c 'import os; os.setpriority(os.PRIO_PROCESS,0,19); os.sched_setaffinity(0,{0,1,2,3}); os.execvp("cargo",["cargo","test","--release","-j","4","-p","rpv","--lib","playback_audio::oracle::whole_file_pcm_matches_ffmpeg","--","--ignored","--exact","--nocapture"])'
```

The whole-episode output oracle takes the same variables and a track that is not
at 48 kHz. It runs the native decoder's PCM through the player's rate conversion
and output callback, pulled in 1024-frame periods as a 48 kHz device would, and
compares every 10 s window with FFmpeg's SoXR conversion: zero lag in every
window, one converter segment, no underrun, the same length and at most -80 dB.
The isolated timing runs cannot reach this path: they use the silent test clock.

```sh
RPV_AUDIO_FILE=/absolute/episode.mkv python3 scripts/cpu-proof-guard.py --heavy -- cargo test -j 4 --release -p rpv --lib audio::episode_oracle -- --ignored --nocapture
```

Native Opus is compared with FFmpeg's `opus` decoder, as in its crate oracle.
All other codecs use the system default decoder. Non-unit MP4 edit-list fixture
has an explicit sample-cut reference described in its README; the generic
whole-file command uses FFmpeg's normal container edits.

`rpv-pktcmp` accepts **one file per invocation**. Run each TS, PS, AVI, FLV, ASF
and Ogg input separately; passing six arguments only compares the first file.
GPU/timing proof remains gated by `docs/plans/2026-11-08-audio-conteineres-player.md`.

Whole-file native-audio results and frozen input identities are recorded in
`target/native-audio-integration/pcm-final-summary.json`. The 12-track Bokurano18
matrix was encoded locally; HE-AAC uses the existing full Jin-Roh movie. The
first TrueHD EOS-mask failure is retained and superseded by its exact rerun.
These CPU checks do not close timing acceptance. `wait-native-audio-episodes.py`
waits for all six phase-3.8 checks and its stopped successful service before
considering display/GPU admission. The phase-3.8 candidate remains intact.

## VP9 desempenho — tarefa53 aprovada até e7096be

Delta importado somente em `rpv-vp9sw`, sem rota no player. Oráculos locais
anteriores preservados: corpus de592identidades fixas, erros terminais e prefixo
explicitamente limitado por `RPV_CONFORMANCE_MAX`; nenhuma redução silenciosa.
A revisão independente do Claude mediu592/592 completos com4threads; os números
32q/s1080p e9q/s4K10bits/8threads são dessa revisão, não nova medição desta sessão.

A integração achou pânico por falta de threads, inclusive num único tile pelo
novo filtro paralelo. Ambos os locais usam criação falível e propagam Io até o
rollback. Teste Linux nega clone/clone3 com EAGAIN só na thread de teste: reproduziu
pânico antes nos planos e tiles, depois retornou erro, reteve exatamente o quadro
anterior e voltou a decodificar serial (`/tmp/quiet-run-0b30d9cj.log`). Fixture
sintética pequena versionada, sem dados externos na suíte normal.

## Histórico: HEVC por software — aprovado5bc03bc, sem rota no player

Importação somente do crate e dos campos adicionais de Slice necessários à CPU.
As listas do parser compartilhado/native continuam em scan diagonal. O software
converte apenas sua cópia owned para raster; Arcs compartilhados permanecem
intactos. O parser retém pesos, SAO, deblock e entry points; a conversão EPB faz
uma passagem linear (regressão:2.107.410leituras→no máximo4.096bytes).

Contrato local: send transacional, entrada≤64MiB, saída≤64quadros/64MiB,
flush descarta para busca e drain() entrega EOF explicitamente. Falha de send
não vaza saída parcial; drain cheio pode ser repetido após consumir a fila.
Cor/full-range pertencem ao quadro e sobrevivem a novos parâmetros. Nove
regressões verdes, incluindo as três verificadas também com reversão temporária
dos fixes. Exemplos e oráculos alimentam AUs e drenam entre sends.

Normal autocontida:14testes/4opt-in, fixture sintética de4quadros reordenados
com hashes literais,7.291bytes com README. Strace normal sem FATE,/media ou
dispositivoGPU em `target/native-video-integration/hevcsw-normal-files.log`.
Clippyworkspace/alltargets-Dwarnings, fmt e checkWindows/alltargets verdes.
Prova final após a correção linear:162vetores completos iguais,0diferentes,
26fora/188identidades SHA verificadas; `/tmp/quiet-run-je_ethms.log`,510,5s.
Ordem do parser:186arquivos/9.511saídas iguais (`/tmp/quiet-run-v6u9thc2.log`).
Fuzz externo curto:634mutações/5,01s/zero pânicos (`/tmp/quiet-run-51bmarup.log`);
não é campanha600s nem novo benchmark. Limite aprovado:Main8bits420, desempenho
1080p7q/s medido pelo Claude, sem nova promessa de tempo real.

Comando reproduzível, em unidadeCPU para evitar que a prioridade do terminal
seja reaplicada aos filhos:

```sh
systemd-run --user --wait --pipe --collect --working-directory="$PWD" --property=Nice=19 --property=CPUAffinity=0-3 --property=CPUQuota=300% --property=MemoryMax=4G --property=MemorySwapMax=0 --setenv=PATH="/usr/bin:$PATH" --setenv=CARGO_TARGET_DIR="$PWD/target/fase3-build" --setenv=RUST_TEST_THREADS=4 /home/pedro/.local/bin/quiet-run cargo test --release -j4 -p rpv-hevcsw --test conformance -- --ignored --nocapture
```

Os binários congelados3.8/áudio permanecem anteriores a esta importação e seus
pins foram conferidos. A rotaVulkan do novo source tree não foi repetida enquanto
as provas protegidas aguardam/rodam; não instalar nem atribuir-lhes essa provaCPU.

## VP9 row pipeline — approved task 54 through f80b23a

Imported the source delta from `f80b23a9087fe7248ad54e2e3782b87f3b2ac586`
without adding a player route. Existing pinned corpus membership, terminal-error
checks, transactional output limits and full flush/reset remain in place.
The row pipeline overlaps reconstruction with loop filtering; a requested single
worker keeps the serial path.

Integration regressions, observed failing before their fixes:

- New filter/tile/plane thread creation uses fallible `Builder::spawn_scoped`;
  Io reaches the existing rollback. The Linux seccomp regression rejects
  clone/clone3 and verifies prior output plus serial recovery. Dropping the
  coordinator's stripe sender also allows receiver shutdown after filter failure.
- A pooled scratch frame retained its pre-filter shadow row across a switch to
  serial decoding. A versioned single-tile keyframe reproduced different samples;
  both frame and part pool checkout now invalidate that transient state.
- Picture allocation is checked before compressed payload parsing: at most
  64 MiB per working frame, including u16 planes, MI/motion metadata and shadows.
  Dimensions use the format's 65536 bound and u64 budget arithmetic, retaining
  valid wide/short scaling pictures (19200x108 and 20400x120). A first, overly
  narrow 8192 dimension limit failed two existing vectors; that failed run is
  retained in `/tmp/quiet-run-lrx6n2c0.log`, not counted as acceptance.

Final normal VP8+VP9: 19 passed, 11 external opt-in;
`/tmp/quiet-run-hxo9f70z.log`. Final integration prefix: 592 identities verified,
up to two frames each, 8 workers restricted to four CPU cores, 592 equal,
0 different/unsupported/errors; `/tmp/quiet-run-era66294.log` (74.6 s).
This is a prefix check. Claude independently approved all frames of 592 vectors
with 8 workers; the reported 37/84 fps at 1080p and 24.5 fps at 4K 10-bit were not remeasured
here, nor independently confirmed on an idle machine.

Short pipeline mutation run: 17563 cases/5 s/8 workers/zero panics,
`/tmp/quiet-run-tisz3bx7.log`; this is not the 600 s campaign.
The existing external mutation test now accepts `RPV_THREADS` explicitly.
Independent concurrency review found the stale-shadow regression above and
confirmed channel cleanup on early spawn errors after the fix. The seccomp
regression denies the first clone; failure of the Nth clone after earlier workers
start remains a test-coverage limitation, checked by reading ownership/drop order.
No Vulkan/window tests, protected candidates, GPU proof criteria or player routes
were changed by this import.

```sh
RPV_CONFORMANCE_MAX=2 RPV_THREADS=8 CARGO_TARGET_DIR=target/fase3-build \
RUST_TEST_THREADS=4 PATH=/usr/bin:$PATH quiet-run nice -n 19 taskset -c 0-3 \
  cargo test --release -j 4 -p rpv-vp9sw --test conformance -- --ignored --nocapture
```

Use a separately owned CPU unit with Nice=19 when the terminal overrides process
niceness. This integration ran with CPUAffinity=0-3, CPUQuota=300%, MemoryMax=4G,
MemorySwapMax=0. Protected phase 3.8/native-audio manifests remain frozen.


## Opus PLC/FEC integration — 2026-11-08

Only the approved `rpv-opus` delta through `8d5a93d` (including its implementation
parent `2d3dbdd`) was imported. The player now calls `send_or_conceal`: missing
PTS intervals and invalid packets use PLC from the last valid synthesis state;
failed synthesis is rolled back before PLC. Unsupported variants still reach
the existing bridge route. Queues remain bounded at 64 outputs. No FEC is
invented by the demuxer: callers with an identified loss can use
`send_fec_for(packet, missing_samples)` with the actual missing 48 kHz duration.
The reference contracts are the [Opus decoder API](https://opus-codec.org/docs/opus_api-1.5/group__opus__decoder.html)
and [decoder source](https://raw.githubusercontent.com/xiph/opus/v1.5.2/src/opus_decoder.c).

All commands below are CPU-only. In this session `/tmp/rpv-cpu` wraps quiet-run
in a user transient unit with absolute Nice=19, affinity 0–3, CPUQuota=300%,
MemoryMax=4G/MemorySwapMax=0, system FFmpeg and target/fase3-build. Equivalent
resource limits are required when reproducing without that temporary helper.

```sh
/tmp/rpv-cpu cargo test --release -j 4 -p rpv-opus
RPV_OPUS_PLC_FILES=/absolute/path/to/real-opus.txt /tmp/rpv-cpu cargo test --release -j 4 -p rpv-opus --test plc -- --ignored --nocapture --test-threads=1
RPV_FUZZ_SECS=5 /tmp/rpv-cpu cargo test --release -j 4 -p rpv-opus --test plc_fuzz -- --ignored --nocapture
/tmp/rpv-cpu cargo test --release -j 4 -p rpv --lib playback_audio::tests
RPV_AUDIO_FILE=/absolute/path/to/bokurano18-matrix.mkv RPV_AUDIO_ORDINAL=7 /tmp/rpv-cpu cargo test --release -j 4 -p rpv --lib playback_audio::oracle::whole_file_pcm_matches_ffmpeg -- --ignored --exact --nocapture
```

The external PLC list contains one absolute Opus filename per line. This run used
Lantern Alley, Softly the Night Falls and Autumn's Breath from Nine Cats One
Life's Hocus Pocus: **first 2,000 packets only**, three loss patterns per file
(1%, 5%, burst of three), not whole-track proofs. Nine patterns passed; worst
peak0.0141206, RMS0.0001182 (`/tmp/quiet-run-v2mfo62n.log`). SILK/hybrid burst
fixtures passed peak0.0061646/0.0079722, RMS0.0002292/0.0002828.

Fresh-state FEC with pre-skip explicitly disabled compares all 1,920/3,840/5,760
mono samples for paired 20/40/60 ms packets: all match libopus exactly. The
40/60 ms 3-second streams both retain their complete 144,000 presented samples.
**Clean SILK drift remains** on these sustained tones: clean peak/RMS
0.02526855/0.00437592 (40 ms), 0.02413940/0.00392052 (60 ms). With loss they are
0.02526855/0.00438046 and0.02499390/0.00398553. Warmed 60 ms FEC has a0.00054932
peak in its first internal frame; the preceding clean packet already differs
by0.00402832. Each post-loss window is checked against its own clean window
with fixed peak2e-3/RMS1e-3 allowances; no old threshold was relaxed. These
whole streams are **not** bit-exact. Oracle also rejects NaN/infinite PCM,
truncated floats, missing packets and missing native suffixes.

Regressions (red→green) cover duration/PTS/DiscardPadding, invalid loss bounds,
TOC/short DTX, 40/60 ms FEC internal frames, per-stream PLC/FEC history, explicit
FEC duration, initial FEC, cropped corrupt tails, coarse container ticks and
post-mutation rollback. Normal tests are self-contained; new fixture provenance
and hashes live in `crates/rpv-opus/tests/data/README.md`.
Local short fuzz: seed0x5250565f504c43,17,038 decoders/76,645 packets/5s,
zero panics or invalid output (`/tmp/quiet-run-ea_ok041.log`); this is not a new
600-second proof. Original task32's long campaign is the Claude-reviewed run.

Player whole Opus PCM recheck:134,206,464 samples, first PTS0/last1397974,
peak0.003160726/RMS0.000013206/relative0.000221699, same as before this
integration (`/tmp/quiet-run-qa_lznwj.log`); native backend through EOF.
17 short-codec bridge comparisons passed (`/tmp/quiet-run-pop73x96.log`).
No presentation, GPU or physical-audio proof was run for this delta. Both
protected candidates retain their manifests; the new source is not promoted
into either pending timing proof.


## Chained Ogg in the player — 2026-11-08

Only approved task33's `d69e152` delta was imported, preserving main's native
container factory and local codec limits. No software-video crate was connected
to the player. Theora still uses the existing CPU FFmpeg bridge.

`Demuxer::packet_stream_info(selected)` reports the last packet's canonical
StreamInfo, stable link/serial epoch and first-coded-packet flag, only when the
packet continues the selected logical track. Track identity is its ordinal
within the media kind, so swapping codec parameters between multiplexed tracks
does not switch the user's selection. Repeated parameters still start a new
codec epoch. All other demuxers keep default behavior.

The media worker drains the old decoder with its original time base, then
rebuilds it with the new headers/rate/channels. Link starts reapply priming;
seeks into the middle do not. Video keeps the device and converts PTS to a
common nanosecond timeline only for segmented files, including queued frames
from the old time base. Audio read-ahead is bounded to a one-second horizon
plus one bounded decoded packet; a video-less tail cannot make the worker
consume the whole file. The worker waits for commands while backpressured.
Track changes propagate to presentation without requiring a user command.

New normal fixtures are generated tones/testsrc2, five Ogg files below70KiB;
all player fixtures total889,582 bytes before the small reference-hash files.
Provenance/hashes/FFmpeg recipes are in `crates/rpv/tests/fixtures/ogg/README.md`.
Normal player tests check14 actual decoded-frame hashes, literal global PTS,
resolutions, codec/rate/channel changes, changed Vorbis headers, repeated Opus
pre-skip, seeking back to the first link, track metadata and audio-only tails.
The common-PTS path is not enabled for ordinary MKV/MP4 files.

Red→green also covers hostile one-byte Vorbis/FLAC comments with correct page
CRC, preserving an existing temporary file (bridge memory oracle now uses
create_new/0600), Theora intra-frame classification, canonical metadata after
seek, unique public track indices with cover art across links, and stable
multiplexed track identity. A mutation omitting the track
ordinal selected4 instead of3 packets; suppressing a repeated Opus reset
produced96,624 instead of96,000 samples. The gap regression observed second
link PTS0.5065 instead of0.5. Global offsets now sum presented link durations,
excluding Opus pre-skip. Both packet oracles independently sum each FFmpeg
link's final packet end, rather than its metadata duration including priming.

```sh
/tmp/rpv-cpu cargo test -j 4 -p rpv-core -p rpv-bridge -p rpv-ogg -p rpv-opus
/tmp/rpv-cpu cargo test -j 4 -p rpv --lib --test subtitle_formats --test subtitle_worker
/tmp/rpv-cpu cargo test --release -j 4 -p rpv-ogg --test conformance -- --ignored --nocapture
/tmp/rpv-cpu cargo test --release -j 4 -p rpv --lib chained_pcm_matches_ffmpeg_link_by_link -- --ignored --nocapture
RPV_FUZZ_SECS=5 /tmp/rpv-cpu cargo test --release -j 4 -p rpv-ogg --lib mutation_campaign -- --ignored --nocapture
```

The helper's resource limits are described above; all checks are CPU-only.
The packet oracle generates12 chains (Vorbis/Opus/FLAC/Theora, same/changed
parameters, three links, A/V), with0 different. Native chained PCM versus
system FFmpeg decoded independently per link:129,664 /95,488 /96,000 samples,
peak4.47035e-8 /5.21541e-8 /2.98023e-8; RMS below9e-9
(`/tmp/quiet-run-qa7wn41d.log`). No threshold was relaxed. Seek into the
second Opus link at global1.0/1.5s retained at least80ms preroll and matched
all96,000 /48,000 suffix floats exactly (`/tmp/quiet-run-193yms1_.log`).
The first attempted seek control used sample-count offsets across the Vorbis
start gap; it was corrected to an independently decoded Opus control. That
attempt is not evidence of a seek implementation bug.

Local short fuzz: seed0x5250564f47473031,3,332 mutations/5.02s, no panic
(`/tmp/quiet-run-nwukp48o.log`); original task33's600s campaign remains the
Claude-reviewed evidence, not a newly repeated claim. Final normal/check logs
are in the current handoff. No GPU/window/physical-audio proof was run for this
source; protected3.8 and native-audio candidates are unchanged, and neither
pending timing phase is closed by these CPU results.


## VC-1 interlaced and HEVC Main10/RExt — approved CPU imports, 2026-11-08

Imported only `crates/rpv-vc1` from approved `771c63c..f2137843014116f12b7e6bdbcb5b2cb3b54457ee`
and `crates/rpv-hevcsw` from `5bc03bc..cf436cb35d1a8943768437c6194e1b8526b31a25`.
The earlier sections above are historical. No player video route was added;
performance remains pending, and these tests do not prove real-time playback.

Main's HEVC transactional send/drain, Arc output queue (64 frames/64 MiB),
per-picture color/full-range, and owned scaling-list conversion are retained
in both sequential and batched paths. Output now carries the actual 420/422/444
8/10/12-bit format with corresponding crop units. Other depths, separate color
planes and mismatched luma/chroma depths return Unsupported before reconstruction.
Batches preflight retained u16 plane bytes against64 MiB before any worker is
started, in addition to the existing output limits. Workers are capped at8;
creating one may return Io rather than unwind. Scoped workers already started
are collected before returning the error; the outer clone rolls back state.

Red→green normal regressions exercise depth9/11/13–16, luma8/chroma9 and other
mismatches, two real64x64 reconstructions exceeding a12288-byte test budget,
and Linux seccomp EAGAIN on clone/clone3. The failed send preserves two queued
frames, and EOF still emits the same two pending frames as the serial control.
A normal whole-packet batch decodes all four generated frames at1/2/4/8 workers
and checks independent literal FFmpeg hashes. Imported external thread tests
and the benchmark used flush (discard) before receive; they now feed access
units and drain. The external thread proof requires nonempty output.

VC-1 validates full-frame plane geometry/capacity at every new P/B/field decode
entry. Field output, references, current field, motion tables/grid and field
parity/index are validated before sampling. The extraction helper is private.
Tests reproduce out-of-bounds panics with truncated planes, reject separately
truncated motion metadata, and accept frame-reference grids without a field's
unused extra sentinel row. The first full sweep caught an overstrict sentinel
requirement, then an oracle adapter that supplied an empty intra map for an I
anchor. That producer now supplies all-intra metadata; no validation or oracle
threshold was relaxed. Failed logs remain in `/tmp/quiet-run-mhjf2nnd.log`.

Final VC-1 full oracle:8/8 files,227 frames,0 different; both filtered and
unfiltered ilaced_twomv checks are13/13, field pictures30/30
(`/tmp/quiet-run-czzjfd46.log`). HEVC initial full oracle:186 files equal,
0 different,2 explicitly outside/188 pinned identities; all three external
cross-thread vectors produced nonempty identical output. Final repetition after the
last depth guard also passed186/0/2 in237.4s (`/tmp/quiet-run-a_6hjbq6.log`);
normal/check logs are recorded in the handoff.

Normal tests for both crates are autocontained (35 passed); new cases reuse
the generated tiny HEVC fixture and synthetic VC-1 inputs. No large fixture
was added. Local short fuzz: HEVC757 runs/5s across8/10/RExt seeds; VC-1
1,540,631 mutations/5s, plus the separate3s smoke, no panic
(`/tmp/quiet-run-85ao83wq.log`). This is not a new600s campaign, and the
existing VC-1 fuzz does not exercise all interlaced reconstruction paths.

Repeat full CPU oracles with the same bounded unit as in the HEVC section,
changing its command to:

```sh
cargo test --release -j4 -p rpv-vc1 -p rpv-hevcsw --test conformance -- --ignored --nocapture
```

Workspace Clippy/all-targets/-Dwarnings, Windows check/all-targets and fmt
are required before committing. Protected timing candidates remain frozen:
none of these CPU results is attributed to their old binaries. No GPU, window,
physical-audio proof, speed claim, installation or push is part of this import.


## Phase 6 container closure (2026-11-09)

The player selects AVI/TS/PS/Ogg/ASF/FLV by signature in `playback_source`, delegates Unsupported/unknown formats to the bridge, and preserves Invalid/Io errors. AVI playback uses the unpacked mode; the demuxer's original packets are compared separately, and `packed_divx_frames_split_like_the_ffmpeg_filter` checks the unpacking contract.

Final evidence: `target/phase6-20261109/audit.json`, `packets-final-v2/results.json`, `fuzz-accepted.json`. The inventory pins every input SHA-256, source and checker are frozen under `frozen/`. **103 nonempty files / 294059 identical packets / zero differences**, plus one explicit no-A/V negative (`id3.ts`). Includes 12 Ogg chains compared link by link and five full-episode container copies. The checker validates codec private data, geometry, sample rate/channels, kind/codec/language/timebase, indices, PTS/DTS/key flags, payloads and EOF. Empty metadata, extra CLI inputs and empty media fail.

TS/PS video initialization remains in the compared Annex-B packets; FFmpeg additionally extracts private headers. This exception is limited to empty native private data, identical H264/HEVC/MPEG1/2 codecs and Annex-B reference headers, in TS/PS extensions. TS AAC LATM similarly carries StreamMuxConfig in-band while the bridge exposes `aac_latm` plus ASC. Both have negative regression tests; nonempty private-data mismatches remain errors. These cases are printed in each file's log. Packet durations derived by codec parsers are not container declarations and are not compared; chained Ogg duration retains its per-link check.

All commands used `/tmp/rpv-cpu`, a user systemd service invoking `quiet-run`, Nice19, CPUAffinity0-3, CPUQuota300%, MemoryMax4G, MemorySwapMax0, RUST_TEST_THREADS4, `/usr/bin` first, `CARGO_TARGET_DIR=target/fase3-build`, and `-j4`. No window/GPU/audio device is opened:

```sh
/tmp/rpv-cpu cargo test --release -j4 -p rpv-ts -p rpv-ps -p rpv-avi -p rpv-asf -p rpv-flv -p rpv-ogg
/tmp/rpv-cpu cargo test --release -j4 -p rpv --features ffmpeg --bin rpv-pktcmp
/tmp/rpv-cpu cargo test --release -j4 -p rpv --lib playback
/tmp/rpv-cpu cargo test --release -j4 -p rpv-ts -p rpv-ps -p rpv-avi -p rpv-asf -p rpv-flv --test oracle -- --ignored --nocapture
RPV_FUZZ_SECS=600 /tmp/rpv-cpu cargo test --release -j4 -p rpv-flv --test mutation mutation_campaign -- --ignored --exact --nocapture --test-threads=1
RPV_FUZZ_SECS=600 /tmp/rpv-cpu cargo test --release -j4 -p rpv-ogg --lib tests::mutation_campaign -- --ignored --exact --nocapture --test-threads=1
```

For each other container mutation campaign substitute the crate in the FLV command. Corpus discovery/counts are pinned by the evidence scripts; a missing/zero-case corpus does not satisfy the proof. Normal fixtures stay below 1 MiB per crate, with provenance under each `tests/data/README.md`. Six final 600s campaigns had zero panics: AVI8536683, TS977034, PS924865, Ogg1083978, ASF1128327, FLV3686163 mutations. Earlier runs with subsequent source edits are preserved as superseded, not counted as final.

## Approved CPU video in the player (2026-11-09)

`Video` uses Vulkan first, then the approved native software factory, then the bridge. The new factory covers VP8, MPEG-1/2, MPEG-4 ASP/H.263, Theora, ProRes, DNxHD/HR, progressive VC-1/WMV3 and VP9. H264/HEVC/AV1 software crates are not connected. Unsupported at send/receive/drain replays a bounded GOP into the next backend. Invalid preserves complete pending pictures, resets references and waits for a new key without permanently selecting the bridge. Input replay is bounded by 16384 packets/64 MiB including packet overhead; recovery output is bounded by 64 pictures/128 MiB.

Normal tests use twelve small versioned inputs (80 pictures), repeat the exact pictures/PTS/format/color after flush, and also exercise the actual demux/media worker to EOF. The VC-1 adapter adds literal FFmpeg hashes, AU transaction/header ordering, retryable drain and held-output regressions. Corrupt/Unsupported/budget tests exercise the player facade, including all three Unsupported stages with a real VP8 decoder. No GPU or audio device is initialized.

```sh
/tmp/rpv-cpu cargo test --release -j4 -p rpv-vp8 -p rpv-mpeg2v -p rpv-mpeg4v -p rpv-theora -p rpv-prores -p rpv-dnxhd -p rpv-vc1 -p rpv-vp9sw -p rpv-avi -p rpv-asf
/tmp/rpv-cpu cargo test --release -j4 -p rpv --lib playback
/tmp/rpv-cpu cargo test --release -j4 -p rpv --lib playback::video::oracle::approved_external_vectors_equal_direct_crates -- --ignored --exact --nocapture
/tmp/rpv-cpu cargo test --release -j4 -p rpv --lib playback::video::oracle::interlaced_vc1_decodes_natively_equal_to_the_bridge -- --ignored --exact --nocapture
RPV_FUZZ_SECS=600 /tmp/rpv-cpu cargo test --release -j4 -p rpv-vc1 --test player streaming_mutation_campaign -- --ignored --exact --nocapture
```

The external player test verifies the existing pinned corpora before decoding. The measured gate is **635 complete files/9644 pictures/zero differences** against independent direct crate constructors, with PTS, pixel format and color included. VP8 is 17/844, MPEG-2 is 9/444, MPEG-4/H263 is 13/865, Theora is 2/18, ProRes is 8/15, DNxHD/HR is 9/32, progressive VC-1 is 6/184 and VP9 is 571/7242. VP9 validates all 592 identities but excludes 21 long/unspecified-count inputs from this player gate; they retain their separate full crate proof. VP3, four MPEG-4 variants outside the approved subset and the two interlaced VC-1 files are explicitly listed in `external-exclusions.json`. Interlaced VC-1 is separately verified through actual bridge fallback (43 pictures), not credited as native progressive output. This is an integration proof, not a new real-time performance claim.

One original test container, `SMM0005.rcv`, yields all 24 payloads then Invalid at EOF in both the bridge and the FFmpeg CLI. The original failed run is retained. Recreate the tested alternative container with:

```sh
mkdir -p target/phase4-player-20261109/remux
/tmp/rpv-cpu /usr/bin/ffmpeg -nostdin -hide_banner -v warning -fflags +genpts -r 25 -i target/fate/vc1/SMM0005.rcv -map 0:v:0 -c:v copy -y target/phase4-player-20261109/remux/SMM0005.mkv
```

The player test independently compares every remux payload to the pinned original RCV packet bytes and requires all 24 packets and exact consumption of the original. It never treats the original EOF error as successful demux. All decoded pictures then match the direct crate. The FFmpeg command may report its known input EOF error even with exit zero; the byte/count assertions are mandatory.

RIFF follow-up: known video tags are ASCII case-insensitive, unknown spellings are preserved, and DVR maps to MPEG2. AVI derives MPEG-4 key flags from VOP headers even when idx1 disagrees, following the [FFmpeg parser output policy](https://raw.githubusercontent.com/FFmpeg/FFmpeg/n8.0/libavformat/demux.c). Both AVI seek modes share anchor selection with at most 4096 candidate probes/256 KiB across the entire operation; exceeding the bound fails explicitly before committing any seek state. The post-review pktcmp repetition is 104 positive files/294087 identical packets/zero differences, plus the same explicit no-A/V negative.

Evidence is under `target/phase4-player-20261109`: `external-results.json`, per-frame hashes, `external-exclusions.json`, `packets-postreview/results.json`, normal/check logs, red/green regressions, per-crate fuzz source snapshots, and `frozen/` with source, normal fixtures, binaries and complete quiet-run logs. Protected graphical candidates and their 1954 pins stay unchanged. Phase 4 as a whole remains open for the other codecs and 1080p/4K real-time measurements.

## Abertura ASS do Bokurano — pixels exatos

A fixture `crates/rpv-assrender/tests/fixtures/bokurano-opening.ass` contém só os
Dialogue 53/54 relatados pelo Pedro. Não exige o episódio. A prova opt-in exige
`cc`, headers/libass, `sha256sum` e a face Trebuchet MS cujo SHA está na referência;
fonte ausente ou diferente reprova explicitamente. A suíte comum continua sem
exigir fontes proprietárias. Os testes geométricos comuns cobrem vazados nos dois
sentidos e preservam componentes de desenho com sentidos opostos.

```sh
python3 scripts/cpu-proof-guard.py --heavy -- env RPV_KARAOKE_OUTPUT="$PWD/target/ass-opening-proof" cargo test --release -p rpv-assrender --test karaoke bokurano_opening_libass_and_exact_pixels -j4 -- --ignored --nocapture
```

São 253 instantes em 2560×1440: 167 dos eventos originais, incluindo 29,9–37,8 s
a cada 100 ms e 32,5 s, e 86 da variante `\k` da linha 53. A original já contém
`\kf` e `\ko`. O hash compara **todos os pixels RGBA** da faixa y=0–200, que contém
a tinta inteira; a fixture registra o SHA da fonte. Sem modo de atualizar goldens.
Separadamente, cada instante exige ao menos 98% dos pixels da união da tinta a
até 12/255 do libass. Isso não alega rasterização bit-idêntica ao libass.
O recibo `exact-pixels.json` só nasce após todos os instantes passarem.

A entrada funcional de fase 3 executa essa guarda por `cpu-proof-guard.py` antes
de adquirir o isolado. O manifesto novo precisa trazer `ass_pixel_test_binary`
incluído em `files`. Retorno 75 preserva a tentativa e cede ao timing/player real;
zero testes ou ausência de recibo não autorizam capturas. Manifestos históricos
continuam associados aos binários com os quais foram medidos.

## VC-1 interlaced and Advanced B natively in the player, 2026-11-10

The FFmpeg-free build now decodes interlaced field and frame pictures and
Advanced B pictures (including half-pel bilinear) in `rpv-vc1`'s streaming
decoder; `Unsupported` remains only for interlaced overlap smoothing, Main
DQUANT/RANGEREDFRM/X8/multires and field-picture slices. The oracle test
`interlaced_vc1_decodes_natively_equal_to_the_bridge` asserts the native
backend, and the FATE sweep no longer excludes `SA10143`/`ilaced_twomv`.

Public samples are pinned by `scripts/fetch-vc1-family.sh` and
`scripts/vc1-family.sha256` (downloaded to `test-data/vc1-family`, read only).
Compare one file against `/usr/bin/ffmpeg -fps_mode passthrough` framemd5:

```sh
RPV_VC1_FILE=<file> cargo test --release -j4 -p rpv-vc1 --test external -- --ignored --nocapture
```

Result: 15 complete samples equal on every picture (7,068 pictures, including
the 1080i field and frame interlaced, EVO, M2TS, WMV and AVI wrappers); the four
truncated samples are equal up to their cut last packet. A real WMV3 Main
704x376 file is equal on all 20,459 pictures; its "bitstream ended" came from
P intra luma reading the sequence AC table instead of the picture one, followed
by the missing Main loop filter/intensity compensation, references cropped to
the display height and a per-block 1MV clamp. Small regressions for each live in
`crates/rpv-vc1/tests/data` (see its README).
