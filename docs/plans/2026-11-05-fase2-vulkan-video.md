# Fase 2: vídeo decodificado pela placa (Vulkan Video), com leitura própria

H.264, HEVC, AV1 e VP9 passam da FFmpeg na CPU para o decodificador da placa; cabeçalhos e referências são lidos por código Rust próprio e o quadro nasce e fica na placa. Efeito: 4K HDR sem a CPU trabalhar, menos consumo, e os quadros já na placa para a interpolação da fase 9.

O que a placa não decodifica continua pela ponte FFmpeg até a fase 4: H.264 10 bits (Hi10p), 4:2:2/4:4:4 e placa sem Vulkan Video.

Medido em 05/11:
- A RTX 3080 Ti (driver 615.78) expõe decodificação H.264, H.265, AV1 e VP9, além de `video_maintenance1/2`, numa fila só de decodificação (família 3). A Intel UHD 630 não tem decodificação por Vulkan.
- O ash fixado (0.38+1.4.352) já traz as extensões e as estruturas `StdVideo*` dos quatro codecs, VP9 inclusive.
- Vetores públicos: FATE h264 140 MB, hevc 84 MB, vp9 4 MB e av1 2 MB; libaom 244 arquivos, 6,5 MB; libvpx vp90/91/92 366 arquivos, 1,87 GB. Total de cerca de 2,1 GB, gratuito.
- `journalctl -k` é legível sem sudo e não registrou nenhum Xid nos últimos 30 dias.

## Contratos

**`rpv_core::bits`** (módulo novo):
- `BitReader<'a>::new(&'a [u8])`
- Leitura: `u(n: u32) -> Result<u32>`, `flag() -> Result<bool>`, `ue() -> Result<u32>`, `se() -> Result<i32>`, `uvlc() -> Result<u32>`, `le(n) -> Result<u64>`, `su(n) -> Result<i32>`, `ns(n) -> Result<u32>`
- Posição: `byte_align()`, `position() -> usize` (em bits), `bits_left() -> usize`
- `pub fn unescape(nal: &[u8]) -> Cow<'_, [u8]>` remove o `0x000003`. Só os cabeçalhos são lidos na cópia limpa. A placa recebe o NAL original, com o código de início `00 00 01`.

**Crates por codec**: `rpv-h264`, `rpv-hevc`, `rpv-av1` e `rpv-vp9`. Rust seguro, sem GPU; a fase 4 reaproveita os mesmos crates.

```
Parser::new(info: &StreamInfo) -> Result<Parser>
Parser::push(&mut self, pkt: &Packet) -> Result<Vec<Event>>   // eventos na ordem de decodificação
Parser::flush(&mut self) -> Vec<Event>                         // fim do arquivo: solta as saídas pendentes
Parser::reset(&mut self)                                       // busca: esquece as referências
enum Event { Params(Params), Decode(Picture), Output { slot: u8, pts: i64 }, Free { slot: u8 } }
```

- O parser escolhe o slot e diz quando ele sai: referência marcada, bumping e `show_existing_frame`. O backend só obedece.
- `Picture` carrega:
  - os cabeçalhos do codec (`header`), já no formato das `StdVideo*` daquele codec;
  - `bitstream: Vec<u8>`, com os NALs e seus códigos de início, ou as OBUs/o quadro VP9;
  - `offsets: Vec<u32>` das fatias ou tiles;
  - o slot e as referências `(slot, info do codec)`;
  - `pts`;
  - `missing: bool`, para referência ausente gerada.
- Limites antes de enviar à placa: tamanho ≤ capacidade, slot < máximo, referências existentes. A fronteira nativa recusa o lote inválido antes de qualquer comando. O `VkDecoder` público entra em ocultação e retorna `Ok(())` por dano de pacote; somente propriedade estática não suportada na abertura retorna `Error::Unsupported` para a ponte. Na drenagem final, Unsupported tardio também não escapa como escolha de software.

**`rpv-vkvideo`** (backend):

```
probe(entry: &ash::Entry, instance: &ash::Instance, pdev: vk::PhysicalDevice) -> Option<Requirements>
Requirements { extensions: Vec<&'static CStr>, decode_family: u32, codecs: Vec<CodecCaps>, query_status: bool, unified_layouts: bool }
CodecCaps { codec: Codec, bit_depth: u8, chroma: Chroma, max_extent: vk::Extent2D,
            max_dpb_slots: u32, max_active_refs: u32, output: OutputMode /* Coincide */,
            film_grain: bool, profile: u32, max_level: Option<u32> /* enum StdVideo do codec */, min_extent: vk::Extent2D, format: vk::Format,
            coincide: bool, distinct: bool, h264_layout: vk::VideoDecodeH264PictureLayoutFlagsKHR,
            bitstream_offset_alignment: u64, bitstream_size_alignment: u64,
            granularity: vk::Extent2D, std_header_version: vk::ExtensionProperties, separate_reference_images: bool }
DeviceContext { entry: ash::Entry, instance, pdev, device: ash::Device, decode: (u32, vk::Queue), compute_family: u32, requirements: Requirements, submit_lock: Mutex<()> }
DeviceContext::headless() -> Result<DeviceContext>               // testes, sem janela
unsafe DeviceContext::adopt(entry: ash::Entry, instance: ash::Instance, pdev: vk::PhysicalDevice,
                           device: ash::Device, compute_family: u32, requirements: Requirements) -> Result<DeviceContext>
    // assume posse exclusiva; extensões/recursos e ambas as filas já habilitados pelo renderer
VkDecoder::new(ctx: &Arc<DeviceContext>, info: &StreamInfo) -> Result<VkDecoder>  // Unsupported: o chamador usa a ponte
VkDecoder::send(&mut self, pkt: &Packet) -> Result<()>
VkDecoder::receive(&mut self) -> Result<Option<GpuFrame>>
VkDecoder::finish(&mut self) -> Result<()>                       // EOF: drena a saída pendente
VkDecoder::flush(&mut self)
GpuFrame { pts: i64, width: u32, height: u32 /* já recortados */, format: vk::Format,
           color: ColorInfo, image: vk::Image, luma: vk::ImageView, chroma: vk::ImageView,
           ready: (vk::Semaphore /* timeline */, u64), lease: Lease /* devolve a imagem no Drop */, crop: [u32; 2] /* origem em pixels */ }
GpuFrame::download(&self) -> VideoFrame                           // só teste: yuv420p / yuv420p10le
```

- Formatos: `G8_B8R8_2PLANE_420_UNORM` e `G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16`.
- Imagens compartilhadas entre as filas por `SharingMode::CONCURRENT`.
- Status de cada quadro por consulta de resultado, quando a placa oferece. Quadro com erro repete o anterior até o próximo keyframe.
- Só o modo `coincide` é implementado. Placa/perfil que não anuncia `coincide` retorna `Unsupported` e usa a ponte. `RPV_VKVIDEO_OUTPUT=coincide` permite fixá-lo nos testes; `distinct` retorna `Unsupported`.

**Ferramentas:**
- `rpv-vkprobe` imprime os codecs e as capacidades.
- `rpv-vkmd5 <arquivo> [--frames N] [--threads 1..4]` imprime um md5 por quadro, no formato de `ffmpeg -f framemd5`.
- `rpv-vkbench <arquivo> [--frames N]` mede contagem, duração e quadros/s sem download nem apresentação, incluindo demux e inicialização.
- `scripts/fetch-conformance.sh` baixa para `test-data/conformance/{h264,hevc,av1,vp9}` e confere o sha256.
- `scripts/vk-conformance.sh <codec>` dá, por arquivo, `igual`, `diferente` ou `software` (fora do suporte), mais um resumo. Sai com erro se algum arquivo der `diferente` ou se aparecer Xid novo no `journalctl -k`.
- Oráculo: `ffmpeg -i f -map 0:v:0 -f framemd5 -pix_fmt yuv420p|yuv420p10le -`, comparando contagem e hashes.

**Player:**
- `enum Frame { Cpu(VideoFrame), Gpu(GpuFrame) }` na fila de `crates/rpv/src/playback.rs`.
- `crates/rpv/src/gpu.rs` cria o device com as extensões e a fila de `probe`.
- `crates/rpv/src/video.wgsl` lê os planos por image views (8 bits; 10 bits alinhados no topo ou na base, por parâmetro).
- O quadro de software sobe para imagens planares R8/R16 por buffer de staging, sem a expansão para u32 e sem `device_wait_idle` por quadro.
- Ordem por faixa: `VkDecoder` primeiro, depois `BridgeVideoDecoder`.
- Flag `--hwdec=auto|no`; o padrão é `auto`.
- `rpv-timing-check <csv> --fps <fonte> [--isolated]`: nos DOIS modos exige desvio TOTAL ≤ 10 ms, zero perdas/cadência incorreta/relatórios ausentes. A opção `--isolated` é preservada por compatibilidade; escolha/jitter/residual são somente diagnósticos e nunca dispensam o limite total (correção do orquestrador, 07/11). CSV de seis colunas preservado.

## Etapas (~1 sessão cada)

- [x] 2.1 Base: `rpv_core::bits` com testes, `rpv-vkvideo::probe` + `DeviceContext::headless` + `rpv-vkprobe`, download dos vetores. Prova:
  - `quiet-run nice -n 10 cargo test -j 8 -p rpv-core`
  - `cargo run -p rpv-vkvideo --bin rpv-vkprobe` lista os 4 codecs com perfis e limites na 3080 Ti
  - o número de arquivos baixados é igual ao da listagem, e o sha256 confere
  - **Medido 05/11:** 6 testes do core + 1 de seleção de saída verdes; 1.232/1.232 sha256 conferidos; RTX 3080 Ti: 11 perfis/profundidades nos 4 codecs, fila 3, DPB 17 (H.264) / 16 (demais), alinhamento 256 bytes, consulta de status disponível; zero Xid. `target/vkprobe-full.log`.
- [x] 2.2 H.264, sintaxe e referências (`rpv-h264`): Annex B e AVCC; SPS/PPS completos (scaling lists, VUI, recorte); slice header; POC tipos 0/1/2; sliding window e MMCO; lacuna de frame_num; bumping; campos e MBAFF marcados; referência ausente gerada. Prova: em cada um dos 191 streams no escopo de `conformance/h264` (quatro FMO excluídos por decisão abaixo), a ordem de saída é igual à ordem de pts do `ffprobe -show_frames`; fuzz do parser por 10 min sem pânico.
  - **Medido 05/11:** 191/191 streams no escopo, 19.234 saídas na ordem do ffprobe, 4 FMO listados para software; 12 testes regulares verdes. Última rodada após todos os guards: semente `0x5250564832363432`, 81.466 mutações / 600,001 s / 0 pânicos / 197 streams de corpus (`target/h264-fuzz-final-v3.log`); duas rodadas anteriores de 600 s também sem pânico.
- [x] 2.3 🔍 H.264 na placa, progressivo: sessão, parâmetros, buffer de bitstream alinhado, DPB em modo coincide, consulta de status, `download`. Prova: `scripts/vk-conformance.sh h264` com todos os progressivos 8 bits 4:2:0 `igual` no modo coincide, o resto listado como `software` e zero Xid.
  - **Medido 05/11:** `scripts/vk-conformance.sh h264`: 98 `igual` / 13.996 quadros idênticos / 0 `diferente` / 97 `software` (70 entrelaçados da 2.4, 20 formatos fora de 8 bits 4:2:0, 3 perfis não anunciados, 4 FMO). Modo coincide; camada de validação sem erros e zero Xid em todos os lotes. `target/h264-gpu-conformance-v2.log`. Duas fixtures: 48 + 48 quadros idênticos, lease preservado após flush e destruição do decoder; 4 testes CPU do backend, workspace e clippy verdes.
- [x] 2.4 H.264 entrelaçado (PAFF, MBAFF) e bordas: troca de SPS no meio, referência ausente, fatia corrompida. Prova:
  - os streams entrelaçados dão `igual`
  - 100 mutações de um arquivo real decodificam sem travar e sem Xid
  - o remux 1080p de 27 GB inteiro dá framemd5 idêntico
  - **Medido 06/11:** conformidade repetida: 165 iguais / 17.863 quadros idênticos / 0 diferentes / 30 software. Remux inteiro: 154.883/154.883 hashes e tamanhos iguais em 2.681,37 s, validação Vulkan sem erros e zero Xid (`target/remux-gpu-full.result.txt`). 100 mutações reais / 3.200 quadros pós-IDR idênticos / zero Xid; troca de SPS/perfil com 4 quadros iguais e lease preservado; lote FMO recusado seguido de 48 quadros iguais. Revisão 2.3 A/B/C/D/F/G/H incorporada; E é a retenção do renderer, testada na 2.5. Fuzz após correção de `is_intra` por todas as fatias: 103.686 mutações / 600,029 s / zero pânicos; ordem 191/191 e 19.234 saídas mantida.
- [x] 2.5 Player com o quadro na placa: `Frame::Gpu`, shader por planos, upload planar do software, semáforo timeline, busca e flush, queda para a ponte. Prova:
  - H.264 real no Hyprland isolado com `rpv-timing-check --fps 23.976` verde
  - PSNR da 1.3 mantido (≥ 45 dB, capturas conferidas)
  - zero bytes enviados por quadro no caminho da placa, pelo contador
  - CPU do processo antes e depois, medida no remux
  - **Medido 06/11:** capturas `target/capturas/2.5-{h264-auto,h264-no,hevc-auto,av1-auto}.png` inspecionadas; PSNR 48,713 / 48,713 / 49,040 / 48,684 dB. Upload H.264 GPU: zero bytes; H.264 software: 86.400 bytes por quadro (planar nativo). Workspace 31 testes do player verdes; clippy verde. Duas provas finais de 60 s, sem outro job GPU: 3.741/3.742 apresentações, zero perdas/relatórios ausentes/cadência incorreta, desvio máximo 8,683/8,166 ms. CPU 23,71 → 3,91/3,92 s por minuto; memória 439.808 → 340.220/339.676 KiB. Quatro saltos no filme com upload zero e troca H.264 GPU→HEVC software→H.264 GPU sem erros de validação; quatro capturas adicionais inspecionadas. Logs `target/player-remux-after-repeat-{one,two}.*` e `target/player-controls.log`. As paradas iniciais não reproduzidas ficam vigiadas na prova integral da 2.11.
- [x] 2.6 HEVC, sintaxe e referências (`rpv-hevc`): VPS/SPS/PPS, com as extensões de faixa; RPS curto e longo; POC; bumping; IRAP/CRA/BLA; RASL/RADL. Prova: ordem de saída igual à FFmpeg nos 186 vetores HEVC com oráculo (dois sem decodificador de referência, identificados abaixo); fuzz por 10 min.
  - **Medido 06/11:** 188 vetores inspecionados; 186 com oráculo / 9.511 saídas na mesma ordem / zero diferenças (`target/hevc-order-final.log`); dois software/sem oráculo. 16 testes regulares verdes, incluindo POC com quadro não referência, EOS/CRA, PPS antes do SPS, hvcC truncado e campo RPS não representável no StdVideo. Fuzz final: semente `0x5250564832363531`, 108.087 mutações / 600,013 s / zero pânicos / 189 streams (`target/hevc-fuzz-final.log`); primeira rodada de 600,003 s também sem pânico. Separador NAL compartilhado: core/H.264 mantiveram os testes verdes; workspace e clippy verdes.
- [x] 2.7 🔍 HEVC na placa: Main, Main10 e RExt se a placa expuser. Prova:
  - `vk-conformance.sh hevc` igual nos suportados
  - um filme 4K HDR inteiro idêntico
  - taxa de decodificação medida
  - **Medido 06/11:** 143 arquivos / 7.902 quadros iguais / 45 software / zero diferenças (`target/hevc-gpu-conformance-final.*`). Filme 4K HDR inteiro: 148.025/148.025 hashes e tamanhos iguais / 3.474,22 s / 586.912 KiB, validação limpa e zero Xid (`target/hevc-4k-gpu-full.result.txt`). Taxa sem download: 1.000 quadros / 5,460 s / 183,146 quadros/s. Regressão H.264: 165 arquivos / 17.863 quadros iguais / 30 software / zero diferenças. Replay/flush/recusa: 144 hashes+PTS iguais, lease antigo preservado; workspace, clippy e build verdes. Candidato imutável e patch preservados em `target/fase2-2.7`.
- [x] 2.8 AV1, sintaxe (`rpv-av1`): OBUs; sequence header; frame header completo (refs, segmentação, filtros, CDEF, restauração, film grain, global motion, tiles); os 8 refs; `show_existing_frame`. Prova: contagem e ordem iguais à FFmpeg nos vetores libaom; fuzz por 10 min.
  - **Medido 06/11:** 255/255 arquivos / 760 saídas na ordem do ffprobe / zero diferenças; sete testes regulares e clippy verdes. Fuzz final: semente `0x5250564156313031`, 12.639.540 mutações / 600,000 s / zero pânicos / 256 streams (`target/av1-fuzz-final.log`). SVC e transação de lote têm regressões vermelho→verde.
- [x] 2.9 🔍 AV1 na placa com o grão desligado; síntese determinística de film grain em compute shader próprio conforme a norma AV1, somente quando o arquivo pedir grão. Prova:
  - `vk-conformance.sh av1` igual nos vetores 8 e 10 bits suportados, contra o libdav1d
  - um AV1 4K de 10 bits e 60 s, codificado aqui com SVT-AV1 em `nice`, idêntico e com a taxa medida
  - **Medido 06/11:** conformidade AV1: 217 arquivos / 668 quadros idênticos / zero diferentes / 38 software (36 abaixo do limite de extensão e dois monocromáticos), todos os logs de validação limpos e zero Xid (`target/av1-gpu-conformance-final.*`). SVT-AV1 4K10/grão, 60 s: 1.439/1.439 hashes e tamanhos iguais ao libdav1d em 42,19 s / 578.832 KiB (`target/av1-4k-grain-gpu-full.result.txt`); taxa sem download: 100 quadros / 3,210 s / 31,157 quadros/s. Fixture AV1: 48 hashes+PTS iguais e lease preservado; busca/recusa: 144 hashes+PTS iguais. Oito testes regulares do parser; ordem repetida 255/255 / 760 saídas; fuzz após a correção do empate: 14.398.866 mutações / 600,000 s / zero pânicos / semente `0x5250564156313031` (`target/av1-fuzz-skip-tie-final.log`). Workspace, clippy e build release verdes.
- [x] 2.10 🔍 VP9, sintaxe e placa (`rpv-vp9`): superframes; cabeçalho não comprimido; refresh de refs; troca de resolução; perfis 0 e 2. Prova: `vk-conformance.sh vp9` igual nos suportados; fuzz do parser por 10 min.
  - **Medido 06/11:** 434 arquivos / 396.468 quadros iguais / zero diferentes / 158 software, validação limpa e zero Xid (`target/vp9-gpu-conformance-v1.*`). Perfil 2 público (160×90) abaixo do mínimo da placa; fixture libvpx própria de 320×180/10 bits: 48 hashes+PTS iguais e lease preservado; busca/recusa: 144 hashes+PTS iguais. Perfil 0: mesmas provas de 48 + 144 quadros. Ordem CPU: 590 arquivos válidos / 398.372 saídas iguais / dois vetores corrompidos confirmados por duas rotas. Preflight CPU: 577 arquivos / 422.326 decodes / 15 software / zero erros. Fuzz final: 28.049.864 mutações / 600,000 s / zero pânicos / 593 streams, semente 0x5250565650393031 (`target/vp9-fuzz-full-corpus.log`). Transação e reserva de resolução: vermelho→verde; workspace, clippy e release verdes.
- [ ] 2.11 Fechamento: os quatro codecs no player, com busca e troca de arquivo. **Estado atual07/11:** gate TOTAL original restaurado; amostras144 aproximada/165 verdes e frequência efetiva medida; duas integrais novas em2560×1440/mode165 são a próxima prova, sem mudar o candidato. Prova:
  - um episódio H.264 inteiro e um filme 4K HEVC no Hyprland isolado 2560×1440 a 165 Hz (amostra a 144 Hz); confirmar a taxa efetiva por actual_ns. Se 165 Hz não for aceito, registrar a tentativa e usar a maior taxa efetiva aceita. Gate ORIGINAL: `rpv-timing-check <csv> --fps 23.976` verde, TOTAL ≤ 10 ms e zero perdas/cadência/relatórios ausentes (nova decisão do orquestrador, 07/11)
  - CPU e memória antes e depois
  - zero Xid
  - a reinstalação fica junto da 1.12, só com o Pedro presente
  - **Medido 07/11, novo cálculo:** episódio protegido completo/101.076 apresentações e HEVC pinned completo/385.118: zero perdas/relatórios/cadência em ambos. Escolha no instante real: 3,081326/3,478719 ms; fase residual nas trocas: 11,091293/11,488770 ms; dois/seis excessos totais ainda sem explicação. Checkers retornam 1; etapa continua aberta. Todos os 13 excessos, com sinais e fórmula da mediana, estão em Decisões. Oito regressões sintéticas verdes, inclusive jitter conhecido ±3 ms, relatório ausente, quadro repetido e EOF. Nenhuma nova integral disparada; 4K extra interrompido e preservado como parcial, isolado desligado, zero Xid.
  - **Parcial 06/11, 19h15:** nova fila de mídia implementada; seis regressões novas, total 167 testes regulares verdes, fmt/clippy/release verdes. Quatro codecs: 16 buscas/quatro trocas, grão/fallback duas buscas cada, seis capturas refeitas e inspecionadas, upload nativo zero, validação limpa e zero Xid. H.264 60 s: 3.743 apresentações/zero perdas/relatórios/cadência/desvio 8,014 ms, CPU 2,69 s/min/RSS 379.748 KiB. HEVC curto após fila ainda reprovou na apresentação; diagnóstico gráfico 120 s passou com 7.485 apresentações/zero perdas/desvio 8,040 ms. Integrais finais ainda pendentes; nenhuma alteração nos critérios.

  - **Rodadas invalidadas 06/11, 18h26 (orquestrador):** player estava com nice, niceness efetiva 6, em máquina compartilhada. Episódio com 11 perdas/desvio 71,952 ms, diagnósticos de 120/300 s e HEVC integral parcial ficam como histórico INVÁLIDO para aceitação, não falha comprovada do player (`target/phase2-player-invalid-nice`). HEVC interrompido por SIGINT, isolado desligado, zero Xid. Repetir episódio inteiro e depois HEVC inteiro SEM nice/niceness 0, conferida no processo, registrando loadavg e /proc/pressure/cpu a cada minuto. Script `target/verify-phase2-normal.py`, wrapper `target/phase2-player-normal.*`; início ~18h29. Critério inalterado. Se perder com prioridade normal, investigar fila/espera bloqueante entre decodificação e apresentação.

## Revisão obrigatória antes da 2.11

Fontes: `target/review-2.7-2.9.md` e `target/review-2.10.md`. Cada correção terá regressão vermelho→verde; só depois repetir conformidade dos quatro codecs. Nenhuma entrada corrompida vai à GPU.

- [x] H.264 G: retomar em SEI recovery point + I não-IDR e provar os quadros durante a ocultação.
- [x] H.264 C/B: bloquear listas incompletas e isolar o teste de slot com quadro antigo.
- [x] HEVC c1: referência ausente causa ocultação até IRAP, nunca queda permanente para software; início no meio de GOP e busca cobertos.
- [x] HEVC a1/a2/a3: dimensões MinCb/pares, teto de fatias/endereço único e extensões de faixa compatíveis com o perfil.
- [x] HEVC c2/c3: ciclo de POC longo reiniciado na fronteira SPS/fatia e RPS sem reviver referência liberada.
- [x] AV1 1/2/3: imagens pares com recorte ímpar, nível 31 sem restrição e limites de escala das referências.
- [x] AV1 4/7/8: keyframe oculto/intra-only em recuperação, troca completa de sequência e limite real de slots.
- [x] AV1 5/6: reciclagem do pool de grão entre resoluções e bits OBU reservados ignorados.
- [x] Grão: variações overlap desligado, faixa limitada e ar_coeff_lag contra libdav1d.
- [x] Fuzz AV1: eventos passam pela validação nativa e coerência de slots/referências, inclusive desde estado vazio.
- [x] `scripts/vk-conformance.sh h264`, `hevc`, `av1` e `vp9`: zero diferentes; zero Xid.

Resultados finais da revisão (06/11, antes da 2.11):
- Conformidade final completa após todas as correções: H.264 165 arquivos / 17.863 quadros iguais / 30 software; HEVC 143 / 7.902 / 45; AV1 217 / 668 / 38; VP9 433 / 396.408 / 159. Total 958 arquivos / 422.841 quadros iguais, zero diferentes, validação limpa e zero Xid. Duração 3.641,780 s, sendo VP9 3.191,355 s (`target/review-conformance-four-final.*`, `target/review-conformance-four-results.json`). Kernel inteiro desde 05/11 21h47 também sem Xid. Correções em 5e891e0.

- Recuperação ampliada: oito testes de status/falta de memória injetados nos quatro codecs, sem esgotar VRAM nem enviar entropia inválida. Status ruim expôs estado H.264 obsoleto ao próximo IDR; reset lógico/nativo corrigido com vermelho→verde (`target/review-native-results-green-v2.*`). A política de Unsupported também cobre a drenagem final.
- HEVC CRA: 84 hashes iguais em cada cenário — início no meio de GOP, busca/flush e emenda sem EOS. H.264: ocultação até SEI não-IDR conferida em pixels e PTS, 72 hashes após retomada (`target/review-regression-all-codecs-final.*`).
- AV1 recuperação: 80 hashes após key oculto + inter perdido na mesma unidade temporal; intra-only não resiliente retoma com um hash igual. Inter perdido invalida os mapeamentos de refresh que substituiria, sem reviver imagem antiga; regressão CPU vermelho→verde (`target/review-av1-lost-refresh-*`).
- Redimensionamento independente: H.264 quatro hashes, HEVC oito, AV1 52 e VP9 oito; todos iguais ao software, dimensões corretas e lease antigo válido. VP9 real 319×179: quatro hashes+PTS iguais com validação limpa.
- Grão: 18 variantes, 72 hashes idênticos ao libdav1d explícito com grão; overlap 0/1, faixa limitada 0/1 e ar_coeff_lag 0/1/2/3 (`target/review-grain-18-variants.*`). Tabelas de teste próprias no formato público documentado pelo libaom: https://aomedia.googlesource.com/aom/+/refs/heads/main/aom_dsp/grain_table.c . Nenhum código externo incorporado.
- Conformidade final já concluída para H.264 (165 iguais / 17.863 quadros / 30 software) e HEVC (143 iguais / 7.902 quadros / 45 software), zero diferentes e zero Xid. AV1/VP9 também concluídos na rodada final acima. Ordem VP9 repetida: 590 arquivos / 398.372 saídas iguais / duas entradas sem oráculo / zero falhas (`target/review-vp9-order-final.log`).
- Fuzz finais dos outros parsers: H.264 623.549 mutações / 600,016 s / 197 streams / semente 0x5250564832363432; HEVC 1.212.437 / 600,000 s / 189 / 0x5250564832363531; VP9 63.678.908 / 600,000 s / 593 / 0x5250565650393031. Zero pânico nos três (`target/review-three-parser-fuzz-final.log`). Workspace atual: 161 testes regulares verdes; fmt/clippy e build release verdes.
- Novo fuzz AV1: primeira rodada 71.129.860 mutações / 600,000 s / zero pânico ou incoerência / 277 streams, com eventos na validação nativa e metade das mutações desde vazio. Segunda rodada após o guard de refresh perdido: 48.499.011 mutações / 600,000 s / 24.249.506 desde vazio / 279 streams / zero pânico ou incoerência (`target/review-av1-native-fuzz-v2.log`), semente 0x5250564156315232.

- HEVC a1/a2/a3/c2/c3: regressões vermelho→verde em `target/review-hevc-{geometry-tools,slices-parser,slices-native,long-cycle,rps-revive}-*.log`; parser: 21 testes regulares verdes; ordem repetida 186/186 arquivos e 9.511 saídas iguais (`target/review-hevc-order.log`). Limites de fatias vêm da tabela A.8 e do número de CTBs; todos os endereços são únicos nas duas fronteiras.
- AV1 1/2/3: testes vermelho→verde; SVT real 1920×817/10 bits com grão e 319×179/8 bits sem grão, quatro hashes+PTS iguais cada; nível 31 real, 48 hashes+PTS iguais. Validação limpa e zero Xid (`target/review-av1-odd-full-v2.*`, `target/review-av1-odd8-full.*`, `target/review-av1-level31-full.*`). Escala checada em cada referência pelo parser e nas duas fronteiras nativas, também no VP9; sem overflow.
- AV1 5/6/7/8: pool libera 98 imagens antigas sem lease em teste de redimensionamento; bits OBU reservados ignorados (forbidden bit continua recusado); sequência nova com DPB vivo recusada por identidade do snapshot validado; substituição de camada SVC libera a apresentação inferior antes de escolher slot entre 0 e 8. Todos com vermelho→verde (`target/review-av1-{grain-pool,obu,sequence,slot}-*.log`). O item 4 ganhou as provas de recuperação acima.
- Regra comum: quatro testes GPU vermelho→verde; por codec, oito quadros repetidos com PTS atual, 48 hashes+PTS iguais após retomada e lease antigo válido. Outro vermelho→verde provou reuso do MESMO array de imagens em recuperação do mesmo tamanho nos quatro codecs, evitando duplicar a residência (`target/review-recovery-memory-{red,green}.*`). Política de Unsupported tardio: quatro reproduções vermelhas e primeira rodada verde (`target/review-opening-policy-*`); abertura continua escolhendo software para propriedades não suportadas.
- H.264: leitura própria de recovery-point SEI, metadados por quadro e finalização explícita do access unit no backend; x264 open-GOP gerado aqui, retomada não-IDR no pacote 21 com 72 hashes iguais ao software (`target/review-h264-open-gop-{red,green-v1}.*`). Listas ativas e alvos de reordenação ausentes, inclusive lista B não vazia, e slot antigo aguardando saída têm testes CPU vermelho→verde. Repetir a conformidade antes de marcar os itens H.264.
- VP9: contexto intra/resilient normalizado a zero após interpretar o índice sinalizado; intra-only só retoma com contexto 0 realmente reinicializado. Alinhamento e sobra do superframe ignoráveis; cor 6 preserva a interpretação padrão. Testes vermelho→verde. Reserva inicial passa a ser a dimensão física real/par; keyframe 320×180→512×288: oito hashes e dimensões iguais, lease antigo preservado (`target/review-vp9-resize-{red-v2,green-v2}.*`).

## Riscos

- **Entrada corrompida na placa pode travar a GPU.** Esta RTX já precisou de reinício. Mitigações:
  - validar limites antes de enviar;
  - mutação na placa só em lotes pequenos;
  - `journalctl -k` conferido antes e depois de cada lote, com parada e aviso no primeiro Xid.
- Só NVIDIA é testável aqui. Só `coincide` é implementado e medido; placa/perfil sem esse modo retorna `Unsupported` e cai para software. `distinct` fica de fora por não ser testável nesta máquina e pelo risco de GPU sem teste.
- A síntese de grão AV1 é feita em compute shader próprio, determinístico conforme a norma, sobre o quadro decodificado sem grão na placa. O gate é framemd5 idêntico ao libdav1d com grão; arquivos sem grão não passam pelo shader.
- Entrelaçado sai em campos tecidos. O desentrelaçamento de qualidade é da fase 7, assim como a cor certa do Dolby Vision perfil 5.

## Decisões

### Histerese na escolha do quadro e resultado das integrais RT — 07/11

Lote `target/phase2-player-rt.*` encerrado1/zeroXid/down. Episódio1620,64s/269242 apresentações/166,348Hz: zero perdas/relatórios, desvio3,420ms, mas uma cadência incorreta. PTS1455,205s/seq241848 adiantou a escolha de um vblank e gerou6,8,6, sem atraso de CPU naquele trecho. Teste com106 linhas reais reproduziu a falha no comportamento anterior e passou com histerese; `target/2.11-selection-{red,all-red,all-green}.log`. Nova fase de seleção avança pelo período observado e mantém essa fase enquanto o relógio medido estiver dentro de meio período+0,5ms; acima disso reancora. Busca, pausa, preroll, troca de arquivo/áudio, salto de id ou grande mudança de período descartam a fase antiga. O relógio de áudio, target_ns, actual_ns, CSV e checker continuam reais/inalterados; só o ponto de escolha recebe histerese. Dois testes protegem o empate6,8,6 e a recuperação de fase/discontinuidades. Replay offline do episódio inteiro com período EWMA e atraso de quatro relatórios: zero cadências/desvio4,180626ms; não substitui a prova nativa.

4K RT COMPLETO6174,84s/1025968 apresentações/166,348Hz:110 perdas,16 cadências, zero relatórios ausentes, pior intervalo96,741ms/desvio16,817ms: REPROVADO. Maiores intervalos perto da fonte4936–4941s; não atribuir à CPU ou paginação sem evidência por evento. Ambos os compositores mantiveramRR1/VmSwap0 nas135 amostras; player/workerSCHED_OTHER/nice0. Nenhum backend ou consulta de tempo foi alterado. Replay com histerese preserva as16 cadências e desvio16,817ms do4K: o ajuste do episódio NÃO resolve nem apaga essa falha. Instrução seguinte do orquestrador: terminar4K, aplicar a histerese e repetir SOMENTE o episódio inteiro, mantendo gateoriginal. A2.11 permanece aberta enquanto houver falha integral não resolvida.


### Escalonamento dos compositores privados — 07/11

A integral em modo165 (~166,342Hz) com cage SCHED_OTHER terminou o episódio com269109 apresentações, desvio total6,117ms, mas cinco perdas e três cadências incorretas; zero relatórios ausentes. O 4K dessa configuração foi interrompido por instrução do orquestrador após cerca de24min, preservado em `target/2.11-highrate-hevc4k-stopped-other-partial.*`; não é integral nem prova final. Motivo em `target/phase2-player-highrate-STOPPED.md`. Ambos os compositores foram encerrados e não houve Xid.

O cage privado esperava CPU14–19ms enquanto o Hyprland aninhado já usava SCHED_RR1. Decisão do orquestrador: cage também em SCHED_RR, prioridade1, para representar a entrega pelo KMS do uso real. Aplicado SOMENTE aos TIDs do cage identificado na sessão privada do isolado, com `chrt -r -p 1 <tid>`, sem sudo. Limite RLIMIT_RTPRIO70. Verificação antes/depois com `chrt -p` confirmou cage OTHER0→RR1 e Hyprland RR1 preservado; `target/phase2-rt-controls-{policy-before,compositor}.json`. Enum2 significa SCHED_RR, não prioridade2. Player e worker continuam SCHED_OTHER/niceness0. Proteção CURRENT|FUTURE e tetos privados1/2GiB preservados, ambos sem swap. Nenhum processo da sessão real foi alterado.

Amostras RT60s concluídas e aceitas: episódio9969 apresentações/166,352Hz/desvio3,060ms; HEVC9971/166,365Hz/desvio3,090ms, ambos zero perdas/cadência/relatórios ausentes. Preflight0/zeroXid/down.

Prova iniciada: episódio e 4K completos nessa configuração, mesmo binário/checker, mesmo modo2560×1440@165 (~166Hz real), gate ORIGINAL total≤10ms/zero perdas/cadência/relatórios ausentes. Prefixo `target/phase2-player-rt.*`; carga e pressões CPU/memória, swap e políticas por minuto. A mudança de ambiente não fecha a2.11 sem as duas integrais aprovadas.


### Gate original restaurado e frequência real do isolado — 07/11

Correção do orquestrador: “explicado por jitter” deixa de ser gate. `--isolated` mantém os diagnósticos, mas nos dois modos o checker exige TOTAL ≤ 10 ms e zero perdas, cadência incorreta e relatórios ausentes. TDD: testes antigos aceitavam ±11 ms quando o jitter explicava; as duas regressões falharam antes da correção e passaram depois, preservando os cálculos. `target/2.11-original-gate-{red,green}.log`.

Ruído do áudio medido SEM repetir integrais: para cada linha ativa, erro = (audio_clock_ns − actual_ns) − (audio_primeira_linha_ativa − actual_primeira_linha_ativa). Só se remove a origem dos relógios, sem ajustar inclinação nem esconder deriva. Quatro/duas linhas iniciais de preroll pausado excluídas; todas as outras entram. Desvio padrão populacional; pior = maior valor absoluto em relação à primeira amostra ativa.

| Integral existente | Amostras ativas | Média (ms) | Desvio padrão (ms) | Pior absoluto (ms) |
|---|---:|---:|---:|---:|
| Episódio protegido | 101.072 | -0,000146714 | 0,000333222 | 0,025545 |
| 4K pinned | 385.116 | 0,000402806 | 0,000810017 | 0,461191 |

Evidência `target/2.11-audio-clock-noise.json`, com SHA-256, fórmula, linha pior e estatísticas também dos incrementos locais (Δáudio − Δactual). Atenção à inferência: estas integrais usam `RPV_TEST_AUDIO_CLOCK=1`, relógio silencioso simulado por Instant, não um dispositivo de áudio físico. O campo CSV já extrapola o relógio para actual_ns; estas estatísticas medem a consistência do relógio registrado. O ruído MEDIDO não confirma a hipótese de vários ms vindos do relógio; não atribuir a ele os excessos de 11 ms. A prova com áudio físico continua na 1.12 com Pedro.

Achado da configuração: o helper externo força `${size}@60Hz` no cage, mesmo que a saída aninhada anuncie outra taxa. A nova tentativa configura tanto o cage privado via wlr-randr quanto o Hyprland privado via `hypr-isolado monitor`; mede frequência por actual_ns antes das integrais. Não altera o helper instalado, a sessão real, o player ou sua previsão. Mesmo compositor protegido CURRENT|FUTURE, player/worker NI0 e registro por minuto de carga/pressões CPU e memória. Probes/amostra a 144 Hz antes das integrais; previsão ~130 min de mídia mais amostras, custo de ferramentas US$0. Primeiro Xid para tudo permanentemente. Etapa permanece aberta até os dois checkers originais verdes.

Probe encerrado, `target/phase2-highrate-probe.*`, zero Xid: modo2560×1440@165 aceito em ambas as camadas;20s/3326 apresentações/166,4016Hz REAIS. Pedido144 aceito,20s/3327/166,4066Hz: anúncio144 não comprova144 real. Controles medem a alternativa configurável pai142,857/filho144 para se aproximar da taxa solicitada, sem alterar bibliotecas/timers. O modo165 aceito será usado nas integrais, registrando166,4Hz efetivos em vez de fingir165 exatos. Os seis PNGs highrate foram abertos e inspecionados, imagens/recorte/cores corretos; quatro codecs16buscas/quatro trocas e grão/fallback já passaram na validação.

Controles/amostras antes da integral, `target/phase2-highrate-controls.*`, lote encerrado0/zeroXid: amostra144 aproximada usa pai142,857/filho144, entrega142,596Hz efetivos (não144 exatos);8543 apresentações/zero perdas/relatórios/cadência/desvio total4,093ms. Modo165: episódio60s/9965 apresentações/166,176Hz/zeros/desvio3,028ms. HEVC60s:9958 apresentações/166,180Hz/zeros/desvio total3,391ms. As seis capturas em2560×1440 foram inspecionadas; validação limpa e upload nativo zero. Oito regressões e176 testes workspace, fmt/clippy/release verdes. As integrais seguem SEM alterar o player, helper ou checker; o modo configurado165 entrega aproximadamente166,2Hz e é declarado assim nos resultados. A diferença para144 decorre da taxa efetiva observada; não se conta a amostra como prova exata do monitor físico144Hz, que continua na1.12.

### Histórico do critério local — 07/11 (substituído pela correção abaixo)

Decisão do orquestrador: não repetir integrais esperando sorte. A 2.11 usa escolha ≤ 10 ms em todas as apresentações, zero perdas/cadência incorreta/relatórios ausentes e cada excesso TOTAL explicado pelo jitter medido na mesma apresentação. A 1.12, com Pedro presente nos monitores reais, continua exigindo TOTAL ≤ 10 ms, sem `--isolated`.

Fórmulas explícitas do checker (ns): R = mediana dos intervalos `actual_ns` entre ids consecutivos; vblank previsto = `actual_anterior + R`; jitter = `actual_atual − vblank_previsto`. Nas trocas de PTS, total = `audio_clock_ns − PTS×1000`, residual = total − jitter. O CSV já registra o áudio extrapolado para `actual_ns`, portanto não se soma novamente actual−target. Um excesso total só fica explicado se |residual| ≤ 10 ms. A decomposição é LOCAL: não pressupõe que a apresentação anterior já tivesse sido reportada quando o player escolheu o quadro; o CSV não grava essa âncora. Jitter acumulado/feedback atrasado não pode ser atribuído à mesma apresentação sem essa evidência. Não trocar a âncora nem ajustar limites para aprovar.

Escolha em TODAS as apresentações, incluindo repetições: distância do relógio no instante REAL à janela do quadro selecionado, [PTS−R/2, próximo PTS−R/2]. Extremos sem quadro anterior/seguinte ficam abertos; manter o último quadro no EOF é uma escolha válida. Isto evita tratar a idade normal de um quadro repetido como erro áudio-vídeo. A fase total histórica nas trocas permanece separada. Escolha máxima: episódio 3,081326 ms; 4K 3,478719 ms (ambos dentro de 10 ms). A explicação de todos os excessos, porém, NÃO passou: dois/seis não explicados; checkers retornaram 1 e 2.11 permanece aberta.

Reaproveitados sem reproduzir: `target/2.11-protected-episode-full.csv` (101.076 apresentações; mediana 16,020083 ms; jitter absoluto >1/2/3 ms: 98/6/1; pior +3,187264 ms) e `target/2.11-pinned-hevc4k-full.csv` (385.118; mediana 16,021010 ms; 297/33/7; pior +7,746738 ms). Ambos têm zero perdas, relatórios ausentes e cadência incorreta; upload nativo zero, prioridade do player/worker 0, zero Xid. A pressão de CPU/memória por minuto já está nos arquivos `target/phase2-player-{protected,pinned}-load.jsonl`. SHA-256 dos CSVs em `target/2.11-jitter-input-sha256.json`; resultados independentes em `target/2.11-jitter-existing-integrals.json`; logs do checker em `target/2.11-jitter-{episode,hevc}-check.log`.

Todos os excessos totais, com sinal, em ms:

| Fonte | Seq | Total | Jitter local | Residual | Explicado |
|---|---:|---:|---:|---:|---|
| Episódio | 7657 | 10.053919 | 0.862079 | 9.191840 | sim |
| Episódio | 7805 | 11.201553 | 0.110260 | 11.091293 | não |
| Episódio | 90981 | 10.055555 | 1.003017 | 9.052538 | sim |
| Episódio | 91022 | 10.071757 | 0.003256 | 10.068501 | não |
| 4K | 31122 | 11.487403 | -0.001367 | 11.488770 | não |
| 4K | 39997 | 10.361091 | -0.002483 | 10.363574 | não |
| 4K | 57110 | 10.013756 | 0.184187 | 9.829569 | sim |
| 4K | 59429 | 10.252658 | 2.134225 | 8.118433 | sim |
| 4K | 70130 | -10.504486 | -0.002008 | -10.502478 | não |
| 4K | 78403 | 11.113868 | 0.567682 | 10.546186 | não |
| 4K | 118106 | 10.886175 | 0.462170 | 10.424005 | não |
| 4K | 211349 | 10.719043 | 0.001804 | 10.717239 | não |
| 4K | 226618 | 10.172590 | 7.746738 | 2.425852 | sim |

Fixture versionada `crates/rpv/tests/fixtures/vblank-jitter.csv`: transição com total 11 ms = residual 8 ms + jitter 3 ms; isolado aceita, monitor real recusa. Oito regressões cobrem sinais ±3 ms, limite inclusivo de 10 ms, erro sem explicação, lacuna de relatório, quadro repetido e EOF. Vermelho→verde: `target/2.11-jitter-check-red.log`, `target/2.11-jitter-every-present-red.log`, `target/2.11-jitter-eof-red.log`, `target/2.11-jitter-check-green.log`. O checker antigo aceitava uma lacuna real de relatório (exit 0), registrado em `target/2.11-jitter-missing-old.log`; o novo a recusa nos dois modos.

Verificação final CPU: `quiet-run nice -n 10 cargo test --workspace -j 8` passou com 176 testes/zero falhas; fmt/clippy (`--all-targets`, `-D warnings`) e build release do checker verdes. Logs `target/2.11-jitter-{workspace,fmt,clippy,release}.log`. Checkers dos dois CSVs integrais continuam retornando 1 pelos excessos não explicados, conforme os resultados negativos preservados. Binário do player mantém SHA-256 cea8e8b5b42208c212d922ecf712bade4f2c2a3a1e5d5f8b31a0edb4ca0cf17b; nenhum backend/renderer mudou.

A rodada extra em execução foi interrompida por SIGINT no supervisor após a nova decisão. O finally desligou o isolado, sampler terminou e wrapper confirmou zero Xid. HEVC extra de ~26,6 min preservado em `target/2.11-protected-hevc4k-stopped-partial.csv`, sem contá-lo como integral ou falha de timing; motivo em `target/phase2-player-protected-STOPPED.md`. Nenhum novo experimento de previsão/agendamento entrou no player. As rodadas históricas abaixo mantêm seus resultados sob o critério vigente à época; esta decisão substitui a exigência de repetir as integrais.

- Prova 2.11 de 06/11 22h44 a 07/11 01h00, com previsão original e cage CURRENT|FUTURE: episódio inteiro 1.620,99 s / 100.943 apresentações / 15 perdas / zero relatórios ausentes / cinco cadências incorretas / desvio 47,045 ms; HEVC 4K inteiro 6.174,93 s / 385.118 apresentações / ZERO perdas, relatórios ausentes ou cadência incorreta / desvio 11,487 ms. Ambos reprovados pelos critérios inalterados. Upload nativo zero e zero Xid. As 135 amostras registraram carga 2,27–31,20, pressão CPU avg10 1,05–61,52% e memória 0–6,60%; cage sem swap ou falta grave, mas Hyprland privado chegou a 108.220 KiB de swap. Arquivos completos em target/phase2-player-pinned*, inclusive resultados e resumo; não invalidar nem apagar esta rodada. Recursos CPU/RSS por minuto: H264 12,77 s/465.672 KiB → 4,23 s/385.708 KiB; HEVC 91,20 s/1.147.836 KiB → 3,09 s/436.200 KiB. Remux nativo de 60 s passou, desvio 8,024 ms.
- Proteção de AMBIENTE da prova final, sem mudar player/checker/previsão: helper privado reconhece SOMENTE executáveis cage e Hyprland, via as duas entradas do laço Wayland; mlockall CURRENT|FUTURE com teto de 1 GiB e 2 GiB, respectivamente (mais de duas vezes os VmPeak medidos, 469.200/928.024 KiB). Oito casos CPU passaram: dois pontos de entrada, duas identidades, alocação futura de 16 MiB, limite privado menor e processo estrangeiro sem lock/sem mudança de limite. Vermelho antigo: Hyprland locked=0; verde: 18.992 KiB e teto correto. Logs target/2.11-both-compositors-pin-{red,green}.log. Cage próprio passa a niceness −12, a mesma usada pelo Hyprland; política de escalonamento não é alterada. Player e worker continuam em niceness 0. Quatro janelas com erro AV não tiveram faltas graves, mas cage esperou 7–14,783 ms por CPU em 150 ms; isto fundamenta testar a prioridade, sem atribuir tudo à paginação. Registros target/2.11-pinned-hevc-jitter-correlations.json. Controles com ambas as proteções: 16 buscas/quatro trocas + duas buscas em grão e fallback; seis PNGs refeitos e inspecionados; zero upload nativo/validação limpa/zero Xid. Amostras 60 s: H264 3.745 apresentações / zero perdas/relatórios/cadência / 8,057 ms; HEVC 3.745 / zeros / 8,027 ms. target/phase2-protected-controls.*. As duas integrais com esta configuração ainda são obrigatórias; script target/verify-phase2-protected.py, custo zero/~135 min. 168 testes, fmt/clippy/release frescos verdes (target/2.11-protected-*-final.log).
- Outra hipótese de previsão foi apenas analisada offline e REJEITADA: regressão linear de fase com 128 relatórios e atraso de quatro piorou o mesmo trecho HEVC de 11,487 para 17,273 ms e 200 transições acima de 10 ms (target/2.11-phase-analysis.json). Nenhum código dessa hipótese entrou no player. Não usar análise/replay ou proteção de ambiente como substituto de prova integral verde.
- 2.11, resize sem mudança: o compositor enviou novamente1440×900 quando já havia apresentações pendentes (seq2). O player recriava a swapchain mesmo assim, destruindo a fonte dos relatórios. Teste nativo compara os handles reais: vermelho no código anterior (dois eventos trocaram handle), verde preservando o mesmo handle nos eventos seq0/seq2;250 apresentações, zero perdas/relatórios/cadência e desvio7,944ms. Logs target/phase2-resize-{red,green}.*, roteiro target/verify-unchanged-resize.py. Apenas eventos de janela com extensão diferente recriam; inicialização, OUT_OF_DATE e SUBOPTIMAL continuam forçando recriação. Diagnóstico de handles somente com --log-timing. 168 testes workspace, fmt/clippy/release verdes. Controle final e integrais com cage CURRENT|FUTURE e previsão original ainda pendentes;2.11 continua aberta.
- Proteção completa do cage da prova: teste CPU aloca16MiB depois da entrada no laço. CURRENT sozinho falhou (apenas2.472KiB protegidos); CURRENT|FUTURE passou com18.992KiB, e executável de outro nome permaneceu com0KiB. Limite privado1GiB, com alocação inicial~438MiB e VmPeak anterior~452MiB. A opção futura fica apenas no cage; encerrá-lo libera a proteção, sem configuração global. Logs target/2.11-cage-pin-future-{red,green,foreign}.log. Antes de repetir as integrais, controles/capturas e checks são repetidos com a previsão original.
- Revisão de214073f: PredictionBias foi RETIRADO. A fórmula original absorvia metade do erro constante e oscilava com quatro apresentações em voo (teste vermelho:750.000→575.000ns). A variante com a previsão-base no envio convergiu integralmente a±0,8ms e saturou±1ms, mas continuou reprovando os dois casos de jitter; uma segunda rota, integral com feedback por geração, também não resolveu o replay completo. O experimento não fundamenta mudança no player. Dados medidos (141 apresentações por trecho):52s média(actual−target)=0,008436ms, desvio populacional0,818434ms;1160s média0,014078ms, desvio0,647729ms. O teto experimental±1ms equivalia a1,22/1,54 desvios; não era garantia de correção e as médias quasezero não sustentam offset fixo. Estatísticas em target/2.11-prediction-error-statistics.json; experimentos/dados em target/prediction-rejected. Previsão original restaurada, checker intacto. trace_latency, frame_gap e limiar22ms removidos; aviso acima de50ms só aparece com --log-timing. A prova integral4K com compositor protegido permanece obrigatória e pendente; replay não a substitui.
- Diagnóstico 2.11 (06/11): após o episódio passar com 101.117 apresentações/zero perdas/desvio8,361ms, a tentativa HEVC foi interrompida pelo controle q aos3.899,11s, já reprovada com30 perdas/pior302,106ms/desvio285,777ms; falha parcial válida, não rodada invalidada. No evento211158, acquire bloqueou287,124ms; amostra10ms mostrou Cage22/30 vezes esperando folio, rpv29/30 esperando poll e Hyprland30/30 ocioso. Cage tinha72MiB em swap e20MiB RSS. Hipótese testável: paginação do compositor externo ao player. A primeira proteção usou mlockall(MCL_CURRENT), teto512MiB, e deixou até1.428KiB de alocações futuras em swap. A próxima prova protege mapeamentos atuais E futuros SOMENTE do cage isolado em wl_display_run; limite1GiB, mais que o dobro do VmPeak medido de462.960KiB, com consumo inicial~438MiB. Não se aplica ao player nem a outros apps. Nada muda no sistema ou em outros apps. Fixture CPU: sem proteção falha locked=0; protegida passa locked=2472KiB; outro nome de processo permanece locked=0. O helper fica em target; prioridade normal e checker integral permanecem iguais. Contadores VmLck/VmSwap/faltas de página e pressão de memória serão registrados por minuto, além da carga/CPU. [Semântica de mlockall](https://man7.org/linux/man-pages/man2/mlock.2.html).
- Revisão do buffer a8c0708 (2.11): legendas têm contador de versão no Decoder, atualizado nos três pontos de mutação (entrada, expiração e busca). O worker envia Cues somente quando a versão muda; respostas/metadados têm canal separado, e só quadros ocupam as quatro vagas do canal limitado. Quadros e avisos levam geração; busca/faixa drena a geração antiga antes de confirmar a nova. Regressão com 5.000 cues falhou no canal misto antigo (não cabiam quatro quadros) e passou com exatamente uma mensagem Cues completa e quatro quadros disponíveis, sem consumo prévio (`target/2.11-cues-capacity-red.log`, `target/2.11-cues-player-green.log`).
- Capacidade conferida no código para HEVC 4K e AV1 4K: `video_session.rs::acquire` cria 64 camadas físicas, sem redução por resolução; probe da RTX anuncia DPB máximo 16 nos dois. DPB 16 + pending do apresentador 4 + canal 4 + quadro atual 1 = 25, com 39 imagens de folga. Mesmo somando conservadoramente 16 saídas no Decoder/preroll, uma publicação em curso, uma retenção antiga do renderer e o último quadro bom, são 44/64; referências compartilhadas podem contar a mesma imagem mais de uma vez. O pool não espera lease: esgotamento retornaria erro. AV1 com grão mantém o DPB sem grão nesse pool e usa outro pool de até 64 imagens em `grain.rs`, igualmente suficiente para as saídas retidas. Nenhuma ampliação nem espera por lease foi introduzida. Abertura sem memória continua seguindo a regra de Unsupported; os testes reais 4K e as provas de retenção/flush conferem essa residência.
- 2.11, após reprovação válida do episódio em prioridade normal (quatro perdas/desvio 24,722 ms): leitura, áudio e decodificação passam a um worker único; apresentação consome sem bloquear, com canal exclusivo de quatro quadros e até quatro quadros futuros locais. Busca/faixa confirma nova geração e drena a antiga; Drop fecha consumidor antes de join. O decoder continua esperando o status real da GPU antes de publicar o quadro. Retenção/fences e locks de filas Vulkan preservados em todos os call-sites. Controle compartilhado de áudio inclui o reset da fração de reamostragem. Contratos rpv-core/Vulkan não mudam; organização interna do player separa Decoder de Playback. Seis regressões; nenhuma dependência nova.
- 2.11: registrar também a prioridade de rpv-media e do cage próprio do isolado. Cage foi observado em niceness 10; normalizar SOMENTE esse processo, identificado pela sessão do isolado, para 0 antes da prova. Não alterar prioridades de outras sessões. Uma amostra HEVC pós-fila reprovou na apresentação, mas o diagnóstico gráfico de 120 s não reproduziu o bloqueio; causa longa permanece em investigação até a prova integral.
- Prova de timing (orquestrador, 06/11): `nice -n 10` é obrigatório para build, testes, FFmpeg e SVT-AV1, mas NÃO para o player. O player da prova roda em prioridade normal (niceness 0 conferida), com loadavg e /proc/pressure/cpu registrados a cada minuto. Rodada com prioridade reduzida é inválida para aceitação; não prova defeito do player. Perda em prioridade normal exige investigar fila/profundidade e espera bloqueante entre mídia e apresentação; limites do checker não mudam.

**Tomadas**
- A conformidade VP9 mede também as dimensões reais de vetores com saída de tamanho variável antes da GPU e compara com o probe da placa. Quatro vetores 320×180/240 encolhem para altura 90/120, abaixo do mínimo 128 da RTX; já eram software na prova original, por Unsupported tardio. Agora são classificados como propriedade estática do vetor completo, antes da submissão, sem nomes fixos nem relaxar a recuperação do player. Vermelho reproduzido em `target/review-conformance-vp9-extent-red.log`. Não se falsifica codedExtent por padding para contornar o mínimo normativo (Vulkan Video Coding / VkVideoBeginCodingInfoKHR VUID-07241).
- A conformidade classifica os quatro FMO explicitamente excluídos antes da GPU, assim como os vetores HEVC sem oráculo e os VP9 corrompidos. FM1_FT_E anuncia FMO só depois de quadros comuns; o backend privado continua recusando PPS com grupos antes da submissão, e a API pública mantém ocultação após abertura, conforme a regra única. Regredir a política para permitir software tardio seria incorreto. A rodada inicial reproduziu a classificação errada (`target/review-conformance-h264-fmo-red.log`), sem Xid, e foi interrompida para corrigir o script.
- Revisão VP9: a sintaxe 7.2.5 exige pelo menos um nome de referência com escala válida; nomes não usados podem ter outro tamanho. O parser preserva essa sintaxe e registra separadamente se TODOS os bindings seriam seguros para a GPU. Native preflight e submissão conferem cada referência real. A configuração SVC com crescimento e referências vivas no mesmo superframe exige migração de DPB não implementada; é identificada no primeiro lote, antes de qualquer comando, como propriedade estática para software. O vetor vp90-2-22-svc_1280x720_3.ivf fica nessa classificação; o parser CPU conserva sua ordem completa. Não se substitui referência nem se envia binding fora dos limites. Mudanças independentes em keyframe recriam a sessão.
- Contratos complementares da revisão: H.264 Picture guarda recovery: Option<RecoveryPoint> e Slice guarda active_refs; Parser::end_access_unit drena o quadro completo do pacote no backend, preservando push/flush existentes. VP9 Header guarda o índice de contexto sinalizado e a elegibilidade de escala dos bindings; Parameters identifica configuração espacial que exige migração. Nenhuma dependência nova.
- Regra única de abertura e recuperação dos quatro codecs (revisão 2.10): `Unsupported` somente na abertura, por propriedade estática do stream/placa ou falta de memória ao criar sessão/imagens; a ponte é escolhida nessa abertura. Problema por pacote (limites, referência, alinhamento, superframe, status) descarta até um ponto de retomada válido e repete o último quadro bom, sem trocar para software. Mudança legítima de tamanho em IDR/IRAP/keyframe, sem referências a preservar, recria a sessão na GPU. Imagens 4:2:0 têm extensão física par e recorte visível original. Cada regra terá teste por codec; antes da 2.11, repetir a conformidade dos quatro codecs com zero diferentes e zero Xid.
- Antes da 2.11, incorporar integralmente a revisão do orquestrador `target/review-2.7-2.9.md` (inclui sobra 2.3), com testes vermelho→verde e repetição de vk-conformance H.264/HEVC/AV1/VP9, zero diferentes e zero Xid. A 2.10 fecha primeiro. Capturas da 2.5 aprovadas pelo orquestrador.
- 2.10: perfil 2/10 bits foi testado também em fixture própria libvpx (48 quadros, 320×180), pois o vetor público 160×90 fica abaixo do limite mínimo da GPU. Perfil 0 e perfil 2 têm 48 hashes+PTS e 144 em busca/recusa, todos iguais. Fuzz inclui os 592 vetores e a fixture; limite do corpus elevado a 64 MiB para não excluir os dois largescaling.
- Decisão original da 2.10 substituída pela revisão: VP9 mantinha a mesma sessão e imagem array ao mudar a resolução, para preservar referências e contextos de entropia. Reserva inicial: pelo menos 4096×2304, ou a dimensão inicial se maior, limitada às capacidades; aumento posterior além da reserva retorna Unsupported antes de qualquer comando do lote. A reserva máxima 8192² em 32 camadas de 10 bits exigiria cerca de 6 GiB, contra 3.608 MiB livres medidos; o pool VP9 usa 32 camadas, compatível com os 16 quadros enfileirados e oito referências.
- 2.10: ordem VP9 é comparada por PTS. Em show_existing_frame, o pkt_pos do ffprobe permanece o da imagem original, embora o PTS seja o do novo pacote. Dois vetores conhecidos com entropia/contêiner corrompidos (vp90-2-15-fuzz-flicker.webm e vp91-2-04-yv444.webm) são verificados por duas rotas de software; permanecem no fuzz, mas o script roda o oráculo antes de qualquer submissão VP9 e lista software se ele rejeitar a entrada. Não enviar entropia sabidamente inválida à placa.
- 2.9: o oráculo framemd5 usa -noautoscale. A FFmpeg, por padrão, redimensionava os quadros após a troca de resolução para a resolução inicial, produzindo quatro falsos diferentes; os dois casos FATE (40 quadros) ficaram idênticos ao desativar a escala, e a conformidade inteira é repetida. O libdav1d e o grão continuam habilitados explicitamente.
- 2.9: empate de OrderHint no skip mode mantém o primeiro nome de referência, conforme a norma. O max_by_key de Rust mantinha o último; a prova GPU mostrou repetição de imagem mesmo com status de sucesso. Regressão CPU vermelho→verde e 48 hashes+PTS GPU idênticos após a correção; novo fuzz e corpus completo repetidos.
- 2.9: naga 29 já usado no build do player é reutilizado no build do backend para compilar os shaders de grão próprios; nenhuma nova biblioteca de parser/decoder. Tabela Gaussian_Sequence extraída como dados da tabela normativa AV1 A.2; nenhum código de implementação copiado.
- 2.9: grão é aplicado apenas à saída apresentada, em imagem própria; o DPB permanece sem grão. Shader escreve buffer local e copia para NV12/P010 amostrado, sem exigir STORAGE em imagem multiplanar. Sequence/Picture nativos desabilitam o grão; os parâmetros originais ficam próprios para a síntese.
- 2.9: a view nativa converte CDEF secundário 4 para o valor de bitstream 3 e tamanho de restauração para log2(tamanho)−5, conforme o contrato Khronos; a sintaxe própria preserva os valores normativos para uso em CPU.
- Provas integrais longas rodam com binário imutável, base e patch preservados em target; durante a espera, adianta-se apenas o parser seguinte em CPU. Nenhum lote GPU concorrente; caixas e commits fecham na ordem das etapas.
- 2.8: em SVC são decodificadas todas as camadas do operating point escolhido, preservando suas referências; a apresentação seleciona a camada espacial superior da unidade temporal, como o libdav1d padrão. Pacotes completos do demuxer delimitam unidades temporais; delimitadores OBU também fecham a seleção.
- 2.8: Picture AV1 guarda também sizes dos tiles, frame_header_offset e reference_slots dos sete nomes de referência, necessários ao VkVideoDecodeAV1PictureInfoKHR; offsets/sizes apontam somente aos bytes originais.
- 2.8: os dados próprios AV1 não guardam ponteiros. Os structs StdVideo de sequência, quadro e tiles contêm ponteiros para parâmetros; with_std cria essas views emprestadas somente no callback da fronteira nativa, como já acontece com os parâmetros HEVC.
- 2.7: download de prova usa de um a quatro leitores com fila limitada, leases preservados e escrita ordenada por índice; o padrão continua um. Apenas a ferramenta faz leitura CPU. Amostra 4K de 200 quadros: 23,39 → 16,66 s pela conversão planar sem crescimento por amostra → 5,92 s com quatro leitores; todos os hashes e tamanhos iguais, validação limpa e zero Xid. Não altera o caminho do player.
- 2.7: CodecCaps guarda também max_level (enum StdVideo para H.264/HEVC); ambos os backends recusam nível acima do anunciado antes de criar parâmetros nativos, em todos os call-sites de seleção de capacidades.
- 2.7: sessão, memória, consulta de status, pool de imagens e submissão passam a um núcleo comum interno; as cadeias StdVideo continuam específicas de cada codec. H.264 mantém seus contratos e recebe regressão GPU após a extração. `rpv-vkbench` mede a taxa sem o custo do download e MD5 da ferramenta de conformidade.
- 2.7: level_idc reservado (zero) não tem representação válida no enum StdVideo; esses vetores retornam Unsupported antes da GPU, sem inventar outro nível. Probe ampliado confirma Main10 com amostras de 8 bits e Main Still Picture de 8 bits na RTX, além dos perfis já registrados na 2.1.
- 2.7: todo quadro HEVC recém-decodificado entra como referência de curto prazo (H.265 C.3.4); os NALs SLNR deixam de servir à própria camada temporal, mas ainda podem servir às superiores. IsReference não pode ser inferido pela paridade do tipo NAL. Os dois NUT expuseram a falha em validação, sem Xid; regressão CPU vermelho→verde e 68 hashes GPU iguais após a correção.
- 2.7: mudar para outro PPS já carregado também emite Params, mesmo sem novos NALs de parâmetros; teste do PPS_A_qualcomm_7 reproduz a falha em POC 8 e confere todos os pares ativos.
- 2.6: 188 vetores HEVC são inspecionados. `EXT_A_ericsson_3.bit` tem SPS antigo truncado nas extensões; `TSUNEQBD_A_MAIN10_Technicolor_2.bit` usa luma de 10 bits e chroma de 9 bits. Nenhum produz quadros na FFmpeg instalada (duas rotas: ffprobe com contagem e ffmpeg framemd5, logs `target/hevc-{ext,unequal}-{probe,oracle}.log`); ficam identificados como software/sem oráculo, sem hash inventado. O parser ainda passa esses bytes pelo fuzz em CPU.
- 2.6: comparação de ordem em multiview considera apenas a camada base, como o oráculo. Extensões multilayer/3D não modeladas, PPS fora dos limites normativos e referências não representáveis em StdVideo são sinalizados; a 2.7 deve recusá-los como Unsupported antes de qualquer envio. Bits de extensões futuras declarados ignoráveis pela norma são consumidos até o stop bit.
- 2.6: PPS pode preceder o SPS referido; seus bytes ficam próprios e a leitura contextual ocorre ao ativar o par. Isso preserva o perfil usado para interpretar extensões e evita descartar PPS ainda sem SPS.
- 2.6: o separador genérico Annex B/com prefixo de tamanho passa para `rpv_core::bits::nal_units(data, length_size) -> Result<Vec<&[u8]>>`; `rpv-h264::nal_units` reexporta a mesma função, preservando sua API e seus bytes. HEVC reutiliza o enquadramento sem depender do parser H.264.
- Prova GPU integral não é suspensa com SIGSTOP: uma pausa de mais de 30 s fez a espera Vulkan expirar após a retomada, sem Xid. Resultado parcial não fecha o gate; comparação reiniciada integralmente, sem pausas.
- 2.5: `DeviceContext::adopt` transfere a posse do dispositivo e da instância criados com superfície pelo renderer; renderer e decoder guardam o mesmo `Arc`, mutex de submissão e filas. Sem capacidades de vídeo, o renderer mantém o dispositivo comum e usa a ponte. `rpv` passa a depender de `rpv-vkvideo`, já pertencente ao workspace.
- 2.5: o renderer espera suas fences antes de trocar descritores, staging ou lease; mantém o `GpuFrame` até a última leitura terminar, inclusive durante busca, troca de arquivo e destruição. A revisão 2.3 E fecha por essa retenção, sem permitir reciclar camada em leitura.
- 2.5: queda tardia para software repassa o GOP comprimido (até 64 MiB), drena a ponte a cada pacote e descarta as saídas já enfileiradas; sem GOP disponível, aguarda keyframe. Isso evita EAGAIN e repetição de quadros na mudança de formato.
- Leitura de prova da GPU prefere memória HOST_VISIBLE | HOST_COHERENT | HOST_CACHED, com fallback aos flags obrigatórios; subida de bitstream mantém a seleção anterior. Barreira TRANSFER_WRITE→HOST_READ e fence antecedem a leitura. Amostra de 2.000 quadros idênticos caiu de 66,61 para 45,41 s; não muda o caminho de apresentação sem cópia.
- Aplicação de eventos H.264 é transacional com preflight de todo o lote; falha descarta sessão e DPB lógico juntos. Status ruim repete a última saída válida até IDR; IDR reinicia a sessão. Espera de conclusão malsucedida preserva os objetos potencialmente em uso, em vez de destruí-los.
- Referências inferidas em lacunas são materializadas por um quadro intra I_PCM neutro válido, nunca exibido. O Rust escreve o bitstream próprio e valida seus limites antes da submissão; PPS CAVLC temporário quando necessário. O oráculo CPU confere os pixels neutros; MR3/MR4/MR5 dão 300 hashes iguais cada, cobrindo POC 0/1/2, com validação Vulkan e sem Xid. Nenhum slot inativo é apresentado como referência à placa.
- Contratos 2.3: `finish` drena EOF sem confundi-lo com `flush` de busca; `GpuFrame.crop` preserva a origem do recorte para amostragem/download; `DeviceContext.submit_lock` cobre a sincronização externa de submissão em todas as filas compartilhadas.
- A RTX não anuncia `SEPARATE_REFERENCE_IMAGES`: DPB e apresentação usam camadas arrendadas de uma única imagem array, sem cópia entre elas. O contexto registra esse flag real; o pool não reutiliza camada com lease vivo.
- O caminho simultâneo de vídeo e shader em `GENERAL` requer `unifiedImageLayoutsVideo`; sem ele, `Unsupported` e ponte, até existir outro caminho testado. Não fazer transições concorrentes sobre uma referência que a apresentação ainda lê.
- `rpv-vkvideo` reutiliza `rpv-h264`, a ponte e os demuxers MKV/MP4 do workspace; a ponte só demuxa contêineres legados e calcula MD5 nas ferramentas, nunca decodifica no backend.
- Decisão posterior do orquestrador: os quatro FMO (`FM1_BT_B.h264`, `FM1_FT_E.264`, `FM2_SVA_B.264`, `FM2_SVA_C.264`) saem do escopo da fase 2, pois StdVideo não representa grupos de fatia e a FFmpeg não os decodifica. A prova 2.2 passa a 191/191 no escopo; o backend rejeita `num_slice_groups > 1` como `Unsupported` antes da placa e a conformidade lista `software`. Manter os quatro no fuzz e na verificação CPU de slots.
- A RTX anuncia e habilita `VK_KHR_unified_image_layouts`, incluindo `unifiedImageLayoutsVideo` (consulta independente em `target/vulkaninfo.txt`). O contexto registra o recurso opcional para permitir leitura simultânea do DPB por vídeo e shader em `GENERAL`, evitando cópia de apresentação e transições conflitantes entre filas.
- H.264: eventos carregam snapshots imutáveis de SPS/PPS em `Arc`; `Params::with_std` monta cabeçalhos nativos emprestados durante uma chamada, sem ponteiros persistentes em estado Rust. `Parser::initial_params` permite ao backend rejeitar suporte antes de criar a sessão.
- O teste de ordem percorre os 195 vídeos H.264 do manifesto, incluindo a subpasta FRext; os dois arquivos `md5sum` são metadados. Como os elementares não têm PTS, a posição do pacote identifica o PTS sintético, comparado à ordem de `pkt_pos` de `ffprobe -show_frames`.
- A 2.2 tem quatro FMO sem oráculo confiável na FFmpeg: duas rotas medidas (`ffprobe` e a ponte) dão zero quadros em três e 305 em FM1_FT_E (parser: 300), com diagnóstico de FMO não implementado. A exclusão posterior aprovada pelo orquestrador fecha o escopo em 191 arquivos / 19.234 saídas iguais. Não imitar a limitação do oráculo.
- `probe` recebe também `&ash::Entry`; o contexto mantém o loader vivo e as capacidades consultadas, porque as funções de vídeo de instância não são carregáveis só a partir de `ash::Instance`.
- Capacidades incluem perfil, formato confirmado por consulta, limites mínimos, alinhamentos, granularidade, versão StdVideo, layout H.264 e os dois modos anunciados, para evitar suposições no backend. `Chroma::Yuv420` identifica o único formato planar deste contrato.
- Medição 2.1: o driver desta RTX só anuncia `DPB_AND_OUTPUT_COINCIDE`, confirmado por consulta direta dos flags e consulta separada dos formatos. `distinct` não pode ser forçado nesta placa; AV1 com grão não tem a saída distinta exigida pelo plano. Não se inventa suporte. Baseline só é aceito no layout progressivo (consulta entrelaçada recusada).
- Sintaxe e referências ficam num crate por codec, sem GPU; a fase 4 usa os mesmos crates.
- Parâmetros por `VkVideoSessionParameters`, que funciona em todo driver, recriado quando SPS/PPS muda. Os parâmetros inline do maintenance2 ficam de fora.
- Decisão do orquestrador após a 2.1: implementar só `coincide`; sem esse modo, `Unsupported` e ponte. `distinct` não é testável em nenhuma placa desta máquina; código de GPU sem teste pode travar outra placa. A prova 2.3 usa somente `coincide`.
- Decisão do orquestrador para 2.9: decodificar AV1 com o grão desligado na placa e sintetizá-lo em compute shader próprio, seguindo a norma AV1; síntese determinística comparada ao libdav1d com grão. Arquivo sem grão ignora o shader.
- Filas compartilham as imagens em modo `CONCURRENT`, sincronizadas por semáforo timeline.
- O quadro de software também sobe planar. Acabam a expansão de 4 vezes e a espera total da placa por quadro.
- O oráculo é o framemd5 da FFmpeg em software. Os vetores públicos ficam em `test-data`, ignorados pelo git.
- Normas ITU (H.264/H.265, gratuitas), AV1 e VP9, e o código de referência, são lidos só para entender; nada é copiado.

**Descartadas**
- hwaccel Vulkan da FFmpeg: o plano exige leitura própria.
- VA-API/NVDEC: presos a um fabricante.
- Interface única entre os quatro codecs no backend: o comum é só o modelo de slots e eventos.

## Verificação ponta a ponta

- `scripts/vk-conformance.sh h264|hevc|av1|vp9` sem nenhum `diferente`.
- `quiet-run nice -n 10 cargo test -j 8 --workspace` e clippy `-D warnings` verdes.
- No Hyprland isolado, episódio e 4K com `rpv-timing-check <csv> --fps 23.976` verde (gate TOTAL original); contador de upload zero no caminho da placa; zero Xid novo em `journalctl -k`. Nos monitores reais, em 1.12 com Pedro, o comando NÃO recebe `--isolated` e mantém desvio TOTAL ≤ 10 ms.

Custo em dinheiro: zero (downloads gratuitos, cerca de 2,1 GB). Cerca de 11 sessões. A 1.12 (medição nos monitores reais) continua pendente com o Pedro.

### Revisão VP9 e regra transversal (antes da 2.11)
- [x] Abertura: formatos/capacidades e falta de memória escolhem software; erros por pacote nunca o fazem. Teste nos quatro codecs.
- [x] Recuperação: repetição com PTS atual até ponto válido, sem referências/contextos inventados. Teste nos quatro codecs.
- [x] Tamanho: reserva pela necessidade real, recriação em ponto independente, lote inteiro validado antes da GPU, extensão física par. Teste nos quatro codecs.
- [x] VP9: alinhamento e sobra de superframe ignoráveis, escala de cada referência, cor reservada 6, frame_context_idx normalizado conforme a norma.
- [x] Conformidade final H.264/HEVC/AV1/VP9: zero diferentes, zero Xid.
