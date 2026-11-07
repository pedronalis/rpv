# Fixtures lossless geradas localmente

Geradas com `/usr/bin/ffmpeg` 8.1.3, sem copiar dados do acervo ou do FATE. Cada canal contém um tom diferente, para exercitar escala e ordem de canais. O TrueHD tem 48 AUs/1.920 amostras por canal, 48 kHz/5.1/24 bits. O MLP tem 45 AUs/1.800 amostras por canal, 44,1 kHz/stereo/16 bits; o encoder preenche o último AU de 40 amostras.

Os comandos abaixo partem da raiz do repositório; usar `quiet-run`, prioridade absoluta 19 e afinidade de quatro núcleos ao executar. `-threads 2` limita a FFmpeg. Os oráculos normais leem estes arquivos e exigem igualdade de todas as amostras e da contagem.

```sh
/usr/bin/ffmpeg -v error -threads 2 -f lavfi -i 'aevalsrc=0.05*sin(2*PI*317*t)|0.05*sin(2*PI*401*t)|0.05*sin(2*PI*509*t)|0.05*sin(2*PI*101*t)|0.05*sin(2*PI*613*t)|0.05*sin(2*PI*719*t):s=48000:d=0.04:c=5.1(side)' -c:a truehd -strict -2 -sample_fmt s32p -f truehd -y crates/rpv-truehd/tests/data/surround.thd
/usr/bin/ffmpeg -v error -threads 2 -f lavfi -i 'aevalsrc=0.1*sin(2*PI*317*t)|0.1*sin(2*PI*509*t):s=44100:d=0.04:c=stereo' -c:a mlp -strict -2 -sample_fmt s16p -f mlp -y crates/rpv-truehd/tests/data/stereo.mlp
```

| Arquivo | Bytes | SHA-256 |
| --- | ---: | --- |
| surround.thd | 11.310 | f3b1d248cda957f06dd91455c075aeebcc124390694108495536859f6ed01bd0 |
| stereo.mlp | 2.162 | 8d3979d6efb90d0368c5f5b58aecb1dc900d0991ae0d12a8a9450a47b53c455b |

`fate_atmos_truehd`, `fate_mlp_lossless`, `real_remux_60s`, `mkv_atmos_60s`, `synthetic_encoder_corpus` e `external_mutation_campaign` são opt-in. Os dados e os comandos estão em `docs/testing-external-corpora.md`; quando invocados, dados ausentes causam falha, sem sucesso silencioso. A geração maior inclui fonte de oito canais, mas a FFmpeg instalada faz downmix para seis; a prova de oito canais é o remux real.
