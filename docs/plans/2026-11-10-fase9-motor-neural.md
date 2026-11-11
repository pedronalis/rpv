# Fase 9 — motor neural Vulkan, interpolação, upscale e escada

> [!warning] Parada por decisão do Pedro (10/11/2026)
> Treinar os modelos nesta máquina foi recusado ("Não treinar aqui"). A fase 9 fica parada até nova decisão sobre onde e se treinar.
> Respostas já dadas, valem quando a fase voltar: anime interpola o movimento e mantém o desenho repetido (hold de duplicata); a meta de 2 ms da 9.2 tem uma sessão de tentativa e, sem fechar, segue registrada sem bloquear.

Objetivo: interpolar até a frequência do monitor e ampliar até a resolução da tela com redes e motor próprios, tudo na GPU, sem piorar o gate de tempo.
Aceite: modelos próprios ≥ RIFE 4.25 e SPAN públicos nos mesmos conjuntos de teste, medidos pelo motor Vulkan; 165 Hz no M32Q no degrau que a escada escolher; meta de ≤ 2 ms do grafo 4K retomada.

## Contratos

- **Pré-condição física:** reboot feito, módulo e biblioteca NVIDIA iguais (620.70.06). Até lá não roda nenhuma prova de GPU, nem treino CUDA. Toda medida anterior (3,33 ms, capacidades, suíte de produção) foi feita no driver 615.78.08 e não vale como linha de base desta fase.
- **Crate `rpv-nn`:** motor Vulkan próprio, sem PyTorch, ONNX ou FFI. Os shaders são WGSL compilados pelo naga 29 no build, com as mesmas normalizações SPIR-V da `rpv-image-vk` e todos os SPV aprovados no `spirv-val --target-env vulkan1.3`. O crate reusa o `DeviceOwner` da `rpv-image-vk::production`. Gravação em command buffer emprestado: nada de submit, espera ou leitura de pixels no caminho do player. Teto de memória `NN_BUDGET = 768 MiB`, somado por `VkMemoryRequirements` antes de alocar; o teto de 256 MiB do grafo de imagem não muda.
- **Assinaturas públicas, verbatim:**

```rust
pub enum Precision { Fp32, Fp16Coop }
pub struct Caps {
    pub coop_f16_16x16_f32acc: bool, pub shader_f16: bool, pub storage16: bool,
    pub subgroup_size: u32, pub async_compute_family: Option<u32>,
    pub device_uuid: [u8; 16], pub driver: String,
}
pub enum Activation { Relu, LeakyRelu(f32), Sigmoid, Tanh }
pub enum Op {
    Conv2d { cin: u32, cout: u32, k: u8, stride: u8, pad: u8, dilation: u8, groups: u32 },
    ConvTranspose2d { cin: u32, cout: u32, k: u8, stride: u8, pad: u8 },
    PixelShuffle { r: u8 },
    Warp,                         // sempre fp32, bilinear, borda clamp, fluxo em pixels da entrada
    Act(Activation), Add, Mul, Concat,
    Resize { num: u8, den: u8 },  // bilinear, alinhamento de centros de pixel
    AvgPool2,
}
pub struct Model;
impl Model { pub fn parse(bytes: &[u8], expected_sha256: &[u8; 32]) -> Result<Model>; }
pub struct Plan;
impl Plan {
    pub fn new(owner: Arc<dyn DeviceOwner>, model: &Model, input: [u32; 2], precision: Precision, budget: u64) -> Result<Plan>;
    pub fn allocated_bytes(&self) -> u64;
    pub unsafe fn record(&mut self, cb: vk::CommandBuffer, io: &Bindings, queries: Option<vk::QueryPool>) -> Result<()>;
}
pub fn probe(owner: &dyn DeviceOwner) -> Result<Caps>;
pub fn self_test(owner: Arc<dyn DeviceOwner>, precision: Precision) -> Result<f64>; // erro máximo contra vetor embutido
```

- **Formato `.rpvnn`, little-endian:** magic `RPVNN\0\x01\0` (8 bytes), `u32` com o tamanho do cabeçalho, cabeçalho JSON UTF-8 (`ops`, `tensors[{name,dtype:"f16"|"f32",shape,offset,len}]`, `inputs`, `outputs`, `train_manifest_sha256`), depois os pesos alinhados a 256 bytes. O SHA-256 do arquivo inteiro fica fixado em `crates/rpv-nn/models.sha256`; arquivo com hash diferente é recusado antes do parse. Os arquivos instalados ficam em `$PREFIX/share/rpv/models/`, com os nomes `rpv-vfi-{anime,live}-v1.rpvnn`, `rpv-sr2-{anime,live}-{m,s}-v1.rpvnn` e `rpv-content-v1.rpvnn`.
- **Interpolação `rpv-vfi`, em dois subgrafos:**
  - `par`: roda uma vez por par de quadros fonte, na fila de compute assíncrona quando ela existir. Calcula os fluxos bidirecionais F0→1 e F1→0, a confiança e as features de contexto, sem depender de t.
  - `passo`: roda uma vez por atualização do monitor. Aproxima Ft→0 e Ft→1 a partir dos fluxos do par, refina numa resolução de 1/4 condicionado a t (máscara e resíduo), faz o warp fp32 na resolução de saída e mistura.
  - Precisão: convoluções em fp16 com acumulação fp32 quando houver cooperative matrix; warp, fluxo, t e mistura sempre em fp32.
- **Upscale `rpv-sr2`:** rede ×2 com pixel shuffle, em tamanhos M e S. Roda uma vez por quadro fonte, nunca por atualização. Razões diferentes de 2 usam ×2 seguido do filtro aprovado na fase 7 (Lanczos3 na redução, Catmull-Rom na ampliação). Fonte ≥ saída não passa pela rede.
- **Ordem no quadro:** cor, faixa e matriz → tom no tamanho da fonte (grafo da fase 7) → conversão para o espaço codificado SDR (γ BT.1886, fp16 em storage) → SR (por quadro fonte) → `par` (por par) → `passo` (por atualização) → volta para linear fp32 → overlay de legenda/OSD na resolução da saída → transferência e dither. Legenda e OSD nunca entram na rede. Saída HDR real fica no degrau clássico até ter prova própria.
- **Escolha do instante:** para cada atualização com instante previsto de exibição T no relógio de mídia, toma-se o par com p_i ≤ T < p_{i+1} e α = (T − p_i)/(p_{i+1} − p_i), quantizado a 1/4096. Há **hold** (mostra-se p_i sem síntese) nestes casos: interpolação desligada, corte de cena detectado no `par`, desenho repetido (diferença média codificada < 0,5/255 e máxima local < 4/255), intervalo Δ > 125 ms, ou par atrasado. Par atrasado conta como `late_pair` e nunca bloqueia a apresentação. Pausa congela a última imagem; busca descarta os pares. A tecla `i` alterna sem pausar.
- **Conteúdo:** `enum Content { Anime, Live }`. A decisão é por arquivo, com ≥ 20 amostras nos primeiros 10 s. As features (≤ 64 floats por amostra) são calculadas num kernel WGSL igual à referência Rust; volta para a CPU só esse vetor, nunca pixels. O conteúdo escolhe os pesos de VFI e SR. Os dois tipos abrem interpolados; o desenho repetido do anime é mantido pelo hold de duplicata (leitura adotada, confirmar em Decisões).
- **Escada, verbatim.** Ordem de sacrifício: primeiro precisão do movimento, depois upscale, por último fluidez.

| Degrau | Fluxo (`par`) | Upscale | Fluidez |
|---|---|---|---|
| R0 | 1/1 da fonte (máx. 1080p; 4K começa em 1/2) | SR M | toda atualização |
| R1 | 1/2 | SR M | toda atualização |
| R2 | 1/4 | SR M | toda atualização |
| R3 | 1/4 | SR S | toda atualização |
| R4 | 1/4 | clássico (fase 7) | toda atualização |
| R5 | 1/4 | clássico | a cada 2 atualizações |
| R6 | — | clássico | sem interpolação (fundo clássico, caminho atual) |

  - Critério de sustentável: p99 do caminho crítico por atualização ≤ 50% do período, e GPU ocupada ≤ 75% por segundo, contando par + SR + grafo.
  - No arranque, ≤ 1,5 s de medição por chave; depois o resultado vem do cache.
  - Em execução: 2 atualizações perdidas em 10 s, ou p95 acima do critério, desce um degrau. Sobe de novo só após 60 s verdes com folga ≥ 30%.
- **Cache da escada:** `$XDG_CACHE_HOME/rpv/nn.tsv` (Windows `%LOCALAPPDATA%\rpv\nn.tsv`), gravação atômica. Uma linha por chave: `device_uuid\tdriver\tbuild_sha\tprecision\tsrc_wxh\tout_wxh\trefresh_mhz\trung\tcrit_p99_us\tload_pct`. Driver, build ou self-test diferentes invalidam a linha.
- **Configuração:** chaves `interp=auto|on|off`, `nn-precision=auto|fp16|fp32`, `content=auto|anime|live`. Opções `--nn-rung <R0..R6>` e `--nn-precision <fp16|fp32>` existem só para medição.
- **Perfil:** `RPV_NN_PROFILE=<csv>`, cabeçalho verbatim `seq,rung,kind,alpha_q12,pair_ns,synth_ns,sr_ns,image_ns,total_ns`, com `kind` ∈ `source|interp|hold_cut|hold_dup|hold_gap|late_pair`. O CSV de tempo do player **não muda de cabeçalho**: `source_pts_us` passa a ser o instante representado (p_i + round(α·Δ) na síntese, p_i no hold).
- **Gate de tempo da interpolação:** `rpv-timing-check <csv> --fps <fonte> --interp [--isolated] [--source-pts <lista>]`. Linhas cujo `source_pts_us` é PTS de fonte seguem a regra atual (janela de exposição ≤ 10 ms); as demais são síntese.
  - Na síntese: |audio_clock_ns − 1000·source_pts_us| ≤ 10 ms em toda apresentação.
  - Cadência: avanço do instante entre atualizações consecutivas igual ao período ± 1 ms (em R5, 2 períodos). Fora disso conta em `bad_cadence`.
  - Instantes não decrescem dentro de um trecho contínuo, e nenhum intervalo da fonte pode ser pulado.
  - Continuam valendo perdidos = 0 e sem relatório = 0. `late_pair` = 0 no degrau escolhido, conferido no perfil.
  - O modo antigo, sem `--interp`, não muda.
- **Laboratório:** `lab/nn/` (projeto uv, torch 2.10+cu128 fixado), fora do workspace Cargo e sem ser dependência do player. Scripts `prep.py`, `train.py`, `export.py`, `eval.py` e `vectors.py`. Dados e checkpoints ficam em `/media/SSD/IA/rpv-nn/`, com `manifest.json` (URL, SHA-256, SHA do texto da licença, uso `treino|avaliação`). Teto de disco: 90 GB.
- **Guardas:** CPU sempre pela `cpu-proof-guard.py --heavy`. GPU offscreen pela `phase7-offscreen-guard.py`. Tempo pela `phase3-screen-guard.py`. O treino usa a guarda nova `scripts/phase9-lab.py`: mesma trava `~/.local/share/hypr-isolado/.gpu.lock`, mesmos latches de Xid e mesma regra de ceder; pedaços de ≤ 15 min com checkpoint; saída 75 retoma do último checkpoint. As provas 3.8 → A.3 → 7.8 têm prioridade sobre esta fase.

## Política de prova 80/20

- Cada operação do motor é provada uma vez, por vetores, e não por modelo. Cada arquitetura tem uma prova de paridade motor × PyTorch; cada arquivo de pesos final só confere hash e paridade (segundos).
- A qualidade contra RIFE/SPAN é medida uma vez por modelo final, com a saída do **motor Vulkan** no degrau escolhido, nunca com a saída do PyTorch.
- Episódio integral roda uma vez por caminho compartilhado. O apresentador com interpolação é um caminho só: um episódio integral no M32Q (anime 1080p, SR + VFI, o mais pesado). O 4K live-action e o XG32V rodam 120 s cada.
- Modelos são assets próprios com hash fixado, então não há campanha de fuzz de 600 s. O parser `.rpvnn` só tem testes de truncamento e limites.
- Cada etapa fecha com um comando. Rodada interrompida pela guarda (saída 75) não conta.

## Etapas

- [ ] 9.0 Pós-reboot: capacidades e linha de base no 620.70.
  - Trabalho: novo `rpv-nn-check caps` consulta cooperative matrix KHR (tamanhos e tipos), f16, storage16, controle de subgroup, filas de compute e prioridade global. Repetir a suíte de produção da fase 7 e o banco aquecido (episódio e 4K HEVC). Compilar um shader `coop_mat16x16` de teste e passá-lo pelo `spirv-val`.
  - Prova: `python3 scripts/phase7-offscreen-guard.py -- rpv-nn-check caps --report target/phase9/caps-620.json`. A suíte de produção precisa dar 0 diferentes, e o grafo 4K é medido de novo como nova linha de base.
  - Custo: ≈ 15 min de GPU; PC ocioso sim (telas desligadas); Pedro faz o reboot.
- [ ] 9.1 Dados e licenças.
  - Trabalho: baixar e fixar por SHA os conjuntos da tabela de Decisões. Licença conferida **por título**: título NC ou ND não entra no treino. Extrair só o necessário.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- uv run lab/nn/prep.py --verify-manifest`, com todos os arquivos, licenças e contagens batendo e uso total ≤ 90 GB.
  - Custo: ≈ 60 GB de rede (≈ 1–2 h, dependendo do link) e ≈ 30 min de CPU; PC ocioso não.
- [ ] 9.2 🔍 Grafo de imagem 4K ≤ 2 ms.
  - Trabalho: fundir conversão e escala horizontal (sem gravar o intermediário RGBA32F 4K), e fundir vertical, tom e codificação quando não houver overlay. Sem mudar a aritmética.
  - Prova: suíte de produção 0 diferentes, saída bit-idêntica ao candidato atual nas 2.646.016 repetições aquecidas, e mediana 4K ≤ 2,000 ms no banco aquecido.
  - Regra de parada: uma sessão. Se a meta não fechar, registrar o número e seguir; o grafo sai do caminho crítico por atualização na 9.10.
  - Custo: ≈ 10 min de GPU; PC ocioso sim.
- [ ] 9.3 🔍 `rpv-nn` em fp32.
  - Trabalho: todas as `Op`, o parser `.rpvnn`, orçamento de memória e consultas de tempo. Vetores gerados por `vectors.py` (PyTorch na CPU, determinístico, fp32), cobrindo bordas, tamanhos ímpares, stride, dilation, groups, deconv e warp fora da imagem.
  - Prova: `rpv-nn-check ops --precision fp32` pela guarda, na 3080 Ti **e** na UHD 630, com 0 fora do gate (relativo ≤ 1e-4 para |x| > 1e-2, absoluto ≤ 1e-5 abaixo disso), validação 0 e Xid 0.
  - Custo: ≈ 10 min de GPU nas duas placas; PC ocioso sim.
- [ ] 9.4 🔍 Cooperative matrix fp16.
  - Trabalho: convolução e deconvolução como GEMM implícito em `coop_mat16x16` (A e B f16, acumulação f32). `self_test` no arranque, com queda para fp32 se o erro passar do gate ou se a medida for mais lenta.
  - Prova: `rpv-nn-check ops --precision fp16` com 0 fora do gate (relativo e absoluto ≤ 2e-3), contra referência que emula o arredondamento f16 de entradas, pesos e ativações com acumulação fp32. A mesma entrada duas vezes dá saída bit-idêntica. Microbanco de conv 3×3 64→64 em 1080p: fp16 ≥ 2× mais rápido que fp32, senão o caminho não é ativado. A UHD 630 cai para fp32 sozinha.
  - Custo: ≈ 15 min de GPU; PC ocioso sim.
- [ ] 9.5 🔍 Laboratório e régua.
  - Trabalho: `eval.py` com PSNR, SSIM e LPIPS. RIFE 4.25 (Practical-RIFE, escala 1.0, t arbitrário) e SPAN medidos nos conjuntos de teste. A revisão confere as métricas contra os valores publicados num subconjunto.
  - Prova: `python3 scripts/phase9-lab.py eval-baselines`, que gera `target/phase9/regua.json` com as médias e IC 95% por bootstrap pareado. Esses números ficam congelados como a régua.
  - Custo: ≈ 90 min de GPU; PC ocioso sim.
- [ ] 9.6 🔍 Guarda de treino, piloto e paridade.
  - Trabalho: `phase9-lab.py` em pedaços que retomam do checkpoint. Treinar um VFI pequeno por 2 h, exportar para `.rpvnn` e rodar no motor.
  - Prova: testes da guarda (ceder, Xid, retomada, morte no meio do checkpoint) verdes. `rpv-nn-check model pilot.rpvnn`: motor × PyTorch com PSNR ≥ 60 dB em fp32 e ≥ 48 dB em fp16, e ΔPSNR do conjunto ≤ 0,05 dB.
  - O piloto mede iterações por segundo e **recalcula as horas da 9.7/9.8 para o Pedro aprovar** antes do treino longo.
  - Custo: ≈ 2,2 h de GPU; PC ocioso sim.
- [ ] 9.7 🔍 Treino do `rpv-vfi`.
  - Trabalho: modelo geral, depois ajuste fino para anime. Detecção de corte embutida no `par`.
  - Prova: `rpv-nn-check eval vfi --rung <escolhido>` com a saída do motor.
    - Nos três conjuntos de interpolação: PSNR ≥ RIFE e LPIPS ≤ RIFE (SSIM é só informativo).
    - Conjunto de cortes: 100 de 100 em hold, nenhum quadro misturado.
  - Custo: ≈ 31 h de GPU (≈ 3 noites), mais 1 h de avaliação; PC ocioso sim.
- [ ] 9.8 🔍 Treino do `rpv-sr2`.
  - Trabalho: tamanhos M e S, domínios anime e live. O S aprende com o M próprio.
  - Prova: `rpv-nn-check eval sr`: PSNR-Y ≥ SPAN e LPIPS ≤ SPAN, no live (degradação bicúbica) e no anime (degradação bicúbica + H.264 CRF 23).
  - Custo: ≈ 28 h de GPU (≈ 3 noites), mais 30 min de avaliação; PC ocioso sim.
- [ ] 9.9 Detecção de anime.
  - Trabalho: features na GPU iguais à referência Rust e um classificador pequeno treinado na CPU.
  - Prova: `rpv-nn-check content --sample 200`. Amostra rotulada pela pasta: 100 de `/media/SSD/Animes`, 100 de Filmes, Séries e Documentários, fora do conjunto de treino. Acurácia ≥ 97%, e cada erro conferido à mão.
  - Custo: ≈ 20 min de CPU e 2 min de GPU; PC ocioso não.
- [ ] 9.10 🔍 Apresentador com interpolação.
  - Trabalho: pares no `pending`, α por `presentation_target_ns`, `par` na fila assíncrona, `passo` por atualização, holds, tecla `i`, modo `--interp` do checker, perfil `RPV_NN_PROFILE`.
  - Prova: testes CPU do checker (vermelho→verde para síntese, hold, corte, R5, buraco e pausa). No Hyprland isolado (≈ 62 Hz reais), 120 s anime e 120 s live com `rpv-timing-check --interp --isolated --source-pts` verde.
  - Custo: ≈ 15 min de GPU e isolado; PC ocioso sim.
  - Dependência: 7.8 fechada. Se não estiver, o Pedro decide.
- [ ] 9.11 🔍 Escada.
  - Trabalho: medição no arranque, cache, descida e subida com histerese.
  - Prova: `rpv-nn-check ladder` escolhe e grava o degrau para 1080p→1440p@165, 4K→1440p@165 e 720p→1440p@144. No isolado, com carga artificial de GPU, desce sem perda acima do gate e sobe de novo após a folga. Cache invalidado ao trocar o driver simulado.
  - Custo: ≈ 30 min de GPU; PC ocioso sim.
- [ ] 9.12 🔍 Fechamento físico, junto com a 1.12.
  - Prova no M32Q, com o Pedro presente: episódio anime 1080p **integral** a 164,847 Hz no degrau escolhido, `rpv-timing-check --interp --source-pts` verde e `late_pair` = 0. Depois 120 s de 4K HEVC no M32Q e 120 s no XG32V a 144 Hz. Capturas lado a lado (fonte, R0, degrau escolhido, RIFE) conferidas. Relatório final de qualidade com a régua da 9.5. Revisão independente.
  - Custo: ≈ 40 min de máquina com o Pedro presente; PC sem outro uso.

## Estimativa

- Sessões: 9.3, 9.7 e 9.10 levam ≈ 2 cada; as demais ≈ 1. Total ≈ **16 a 18 sessões**.
- GPU ociosa: ≈ **75 h**, das quais ≈ 61 h de treino e ≈ 4 h de avaliação e bancos. Com reserva de um retreino, ≈ **110 h**, ou 8–11 noites a ≈ 10 h por noite.
- Com o Pedro presente: ≈ 40 min (9.12, dividida com a 1.12).
- CPU: ≈ 3 h somando builds, testes e preparação de dados, sempre pela guarda.
- Dinheiro: só energia. ≈ 0,45 kW × 75–110 h = 34–50 kWh, ou ≈ R$ 35–50 a ≈ R$ 1/kWh (conferir a tarifa na conta). Nenhum gasto em nuvem sem confirmação. Um treino completo em nuvem custaria ≈ US$ 50–150 por rodada, mais o envio dos dados.

## Riscos

- **Driver novo:** até o reboot não há NVIDIA nem CUDA. O 620.70 pode mudar tempos e a precisão já aprovados na fase 7; a 9.0 mede de novo antes de qualquer coisa.
- **Cooperative matrix do naga:** é recurso experimental do wgpu. Se o SPIR-V sair inválido, primeiro normalizar a saída, como já se faz com `workgroup_layout`. GLSL com glslang só entra com decisão do Pedro. Se o driver errar ou ficar lento, o `self_test` cai para fp32.
- **Ficar abaixo da régua:** o RIFE 4.25 treinou com dados não divulgados, e o anime "melhorou bastante" nele; nossos dados de anime com licença limpa são poucos. Mitigações: anime sintético em camadas com oclusão real, ajuste fino e, se ainda faltar, mais horas de treino aprovadas pelo Pedro. Não baixar a régua.
- **Orçamento de 165 Hz (6,06 ms por atualização):** par + SR + grafo + passo podem passar de 75%. A escada existe para isso. O risco aberto é o NVIDIA serializar as filas e o `par` atrasar o `passo`; a 9.10 mede isso, e se acontecer o `par` vira pedaços por atualização.
- **Disco:** /home tem 44 GB livres, o SSD 132 GB. O teto de 90 GB e a limpeza do zip do Vimeo (17 GB) são obrigatórios.
- **Treino disputa a GPU com o uso do Pedro:** só roda com as telas desligadas e cede na hora. O prazo em noites depende disso.
- **Duplicata de anime em vídeo comprimido** não é bit-idêntica. Limiar alto demais inventa movimento no ruído; baixo demais gasta GPU à toa. Calibrar na 9.7 com episódios reais.
- **Rótulo pela pasta** pode estar errado (animação ocidental em Séries). Os erros são conferidos à mão antes de virar reprovação.

## Decisões

**Tomadas (recomendação, uma posição e o motivo decisivo)**

- **Treino próprio local na 3080 Ti, a partir do gabarito, sem destilar RIFE/SPAN.** Motivo decisivo: um aluno que imita o professor não demonstra ser ≥ ao professor no gabarito, e a prova é exatamente essa. As licenças permitiriam: Practical-RIFE é MIT inclusive nos pesos, SPAN é Apache-2.0. Então a licença não é o bloqueio; ela só reforça a decisão já tomada no plano mestre de descartar pesos prontos. RIFE e SPAN entram apenas como régua. Ferramenta de treino (pendência do plano mestre): PyTorch só no laboratório.
- **Dados de treino, só com licença clara e conferida por título na 9.1.** Tamanhos estimados, conferidos no download.

| Uso | Fonte | Licença | Tamanho |
|---|---|---|---|
| Treino VFI live/CG | Filmes abertos da Blender (Big Buck Bunny 60 fps 4K, Sintel, Tears of Steel, Spring, Sprite Fright, Charge) | CC BY 3.0/4.0 | ≈ 15 GB de vídeo, ≈ 25 GB em recortes |
| Treino VFI HFR | Netflix Open Content cujo arquivo de licença diga CC BY 4.0 (candidatos: Chimera 59,94p, Sparks, Nocturne 120 fps, El Fuente) | CC BY 4.0 por título; Sol Levante aparece como NC-ND e fica fora do treino | ≈ 20 GB |
| Treino anime (VFI sintético e SR) | Pepper&Carrot: páginas em alta e fontes `.kra` em camadas; Hero (Grease Pencil, Blender) | CC BY 4.0 | ≈ 10 GB |
| Avaliação VFI | Vimeo-90K triplet test (448×256); ATD-12K test (≈ 2.000 trios anime); conjunto multi-t próprio (trecho 120/60 fps CC BY separado do treino, t = k/5) | sem licença declarada, só avaliação local | 17 GB (o zip sai após extrair) + ≈ 5 GB + 1 GB |
| Avaliação SR | DIV2K validação (live); episódios Pepper&Carrot separados e quadros do ATD-12K (anime) | pesquisa ou CC BY, só avaliação | ≈ 1 GB |
| Régua | RIFE 4.25 (Practical-RIFE); SPAN oficial ×2 (live); SPAN anime público mais usado (AnimeJaNai V3 SPAN se a licença permitir avaliar, senão 2xHFA2kSPAN, CC BY 4.0) | MIT / Apache-2.0 / conferir | < 1 GB |

- **Precisão:** fp16 com cooperative matrix KHR 16×16 e acumulação fp32 nas convoluções; warp, fluxo e mistura em fp32; fp32 completo como queda. Motivo: a 3080 Ti faz fp16 em tensor cores muitas vezes mais rápido que fp32 em shader, e o erro do fp16 aparece medido na própria métrica de qualidade.
- **Prova por tolerância, não bit-exatidão contra o PyTorch.** A ordem de soma do oneDNN e do cuDNN não é estável; reproduzi-la não traz valor. Bit-exatidão só onde importa: a mesma entrada dá a mesma saída (sem cintilação em quadro repetido) e a suíte da fase 7 continua bit-idêntica.
- **Métricas e gate:** VFI com PSNR e SSIM em RGB 8 bits, mais LPIPS (alex, v0.1). SR com PSNR-Y e SSIM-Y, borda = escala, mais LPIPS em RGB. Aprova com PSNR ≥ e LPIPS ≤ a régua em **cada** conjunto, com a saída do motor no degrau que a escada escolhe para o conteúdo de referência. O R0 também é relatado. Motivo: é o único jeito de "≥ RIFE" valer para o que o Pedro de fato vê.
- **Fluxo uma vez por par, síntese leve por atualização, SR uma vez por quadro fonte.** Motivo: rodar a rede inteira por atualização custaria 165 inferências por segundo; o RIFE em TensorRT faz 71–107 por segundo a 1080p numa 3090.
- **Tempo:** o cabeçalho do CSV não muda. O instante representado vai em `source_pts_us`, e o modo `--interp` do checker mantém o limite de 10 ms. Motivo: nenhuma ferramenta nem prova anterior quebra.
- **Episódio integral uma vez por caminho compartilhado.** Só o anime 1080p no M32Q; 4K e XG32V com 120 s.
- **Cooperative matrix só KHR.** Motivo: o naga só gera KHR, e NVIDIA, AMD RDNA3 e Intel Arc expõem KHR.
- **Treino em pedaços pela trava de GPU existente.** Motivo: as regras de ceder e de Xid continuam iguais; só muda a duração do job.

**Descartadas**

- Destilar RIFE ou SPAN, pelo motivo da régua acima.
- Nuvem paga como padrão; só com custo mostrado e confirmação.
- Treinar com Vimeo-90K, ATD-12K, DIV2K ou a biblioteca do Pedro: sem licença clara de treino. Esses servem só para avaliar.
- GLSL com glslang, e a extensão NV antiga de cooperative matrix.
- Interpolar antes do upscale: obrigaria a rodar o SR 165 vezes por segundo.
- RGBA16F no grafo de imagem: já foi reprovado na fase 7, e a rede só usa f16 nas ativações internas.
- Fuzz de 600 s do `.rpvnn`: são assets próprios com hash fixado.
- Filme 4K integral com interpolação: usa o mesmo caminho do apresentador.

**Pendentes do Pedro**

- Aprovar ≈ 75 h (até ≈ 110 h) de GPU ociosa e ≈ R$ 35–50 de energia; o número final vem do piloto da 9.6.
- Confirmar a leitura de "anime mantém o desenho repetido": o anime também abre interpolado, e o hold de duplicata preserva o ritmo do desenho.
- Se a 9.2 não chegar a 2 ms em uma sessão: manter ou aposentar a meta, dado que o grafo sai do caminho crítico por atualização.

## Referências primárias

- [Practical-RIFE: MIT, pesos sob a mesma licença, 4.25 em 19/09/2024](https://github.com/hzwer/Practical-RIFE)
- [SPAN: Apache-2.0](https://github.com/hongyuanyu/SPAN)
- [Vimeo-90K: trios 448×256, teste de 17 GB, sem licença declarada](http://toflow.csail.mit.edu/)
- [AnimeInterp / ATD-12K: código MIT, dados sem licença declarada](https://github.com/lisiyao21/AnimeInterp)
- [Netflix Open Content: CC BY 4.0 com divergências por título](https://sites.google.com/netflix.com/opencontent); [Meridian em CC](https://creativecommons.org/2016/09/16/netflix-releases-meridian-creative-commons/); [panorama dos títulos](https://korben.info/en/netflix-free-4k-hdr-videos-tests-calibration.html)
- [Pepper&Carrot: CC BY 4.0](https://www.davidrevoy.com/article487/license-update-attribution-4-0-international-cc-by-4-0); [fontes do motion comic em CC BY-SA, fora](https://www.blendernation.com/2017/08/14/full-sources-pepper-carrot-motion-comic/)
- [2xHFA2kSPAN: CC BY 4.0](https://huggingface.co/Phips/2xHFA2kSPAN)

---

**O que fica por conferir:** não consegui confirmar a licença do AnimeJaNai nem a licença de cada título da Netflix; os dois ficam para a 9.1, título por título. As horas de treino e os tempos do grafo fundido são estimativas minhas; o piloto da 9.6 e a própria 9.2 dão os números reais.
