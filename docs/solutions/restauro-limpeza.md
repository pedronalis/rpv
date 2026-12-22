# Limpeza proporcional à compressão

Etapa 3, medida em 14/11/2026. `image-clean=no` por padrão; `image-clean=yes`
no arquivo de configuração ou `--image-clean` na linha de comando. A chave
segue o deband na linha de comando (ativa também image-quality), permanece
fora do painel e depende do caminho image-quality.

## Filtro e limite

Bilateral 3×3, sem alinhamento a blocos. Pesos espaciais separáveis ½, 1, ½;
sigma de faixa = ¼ do passo normalizado, convertido à profundidade da fonte.
Suporte de faixa limitado a três sigmas preserva bordas distantes. A força
multiplica a correção; cada amostra fica entre original ±¼·passo·força.
Não há parâmetro por quadro em Settings: força e passo usam prepare_frame.

O shader grava limpeza antes do deband; cada passagem tem sua região compacta
no mesmo buffer, compartilhando a memória transiente da segunda imagem float.
O consumidor reaplica o limite depois da quantização UNORM16 para que ela não
amplie a correção em passos pequenos. Força zero omite o dispatch e lê a fonte
diretamente, sem sequer quantizar seus códigos nos planos compactos.

## Fonte sintética realmente comprimida

Fixture e geração em `crates/rpv-image/tests/fixtures/clean/README.md` e
`scripts/restauro-clean-fixture.py`. QP40 conferido no cabeçalho HEVC;
bitstream de 2.946 bytes, traço de 1 pixel, área lisa e textura. Os testes
usam os planos original/decodificado sem ffmpeg. MSE contra a fonte:

| Região | Antes | Depois |
|---|---:|---:|
| Em volta do traço | 112,315049226 | 82,910195700 |
| Lisa | 0,704545455 | 0,700288253 |
| Textura | 46,995332792 | 26,123324713 |

O filtro identidade provisório reprovou a prova do traço antes da implementação.
Força zero tem comparação bit a bit; entrada aleatória em 8/10 bits limita
todas as mudanças, variando força e passo. Teste adicional cobre proporcionalidade,
equivalência 8/10 bits e rejeição de parâmetros inválidos.

## Quadros reais, referência CPU

Comandos, ambos por cpu.sh: `cargo build --release -p rpv-image --example restore-clean`
e `python3 scripts/restauro-clean-measure.py`. Tempo da medição: 1,4 s.
O script usa o primeiro quadro da janela central da medição da etapa 2,
confere o PTS decodificado contra o PTS do quantizador e executa a referência
nos três planos. Arquivos da biblioteca somente lidos; planos antes/depois,
logs de decodificação e JSON ficam em `target/restauro/clean/`.

Valores em códigos nativos de 10 bits. Contagens comparam o resultado FP64
da referência com a entrada, antes de arredondar o arquivo de visualização.
Cada amostra de luma corresponde a um pixel; Cb/Cr estão em meia resolução.

| Arquivo / quadro | Força | Passo (8 bits) | Plano | Amostras alteradas / total | Mudança máxima | Limite |
|---|---:|---:|---|---:|---:|---:|
| Arion / 3181,470 s | 0,25 | 12,75 | Y | 1.546.153 / 2.073.600 | 2,323182820 | 3,1875 |
| Arion | 0,25 | 12,75 | Cb | 298.679 / 518.400 | 2,204042787 | 3,1875 |
| Arion | 0,25 | 12,75 | Cr | 309.159 / 518.400 | 2,253580265 | 3,1875 |
| Videodrome / 2364,112 s | 0,375 | 14,25 | Y | 1.966.726 / 1.987.048 | 3,800967229 | 5,34375 |
| Videodrome | 0,375 | 14,25 | Cb | 270.336 / 496.762 | 3,595582186 | 5,34375 |
| Videodrome | 0,375 | 14,25 | Cr | 283.898 / 496.762 | 2,863477412 | 5,34375 |

Arion: 1920×1080, PTS 3181470; Videodrome: 1918×1036, PTS 2364112,
ambos em base de tempo 1/1000. A força é a suavizada da janela nativa, não
uma constante escolhida para a medição. Os remux continuam com força zero
pela calibração da etapa 2; o bypass é coberto pelo teste de identidade.

> Scripts de medição citados aqui (`restauro-clean-measure.py`) saíram do repositório em 22/12/2026; seguem no histórico do git.
