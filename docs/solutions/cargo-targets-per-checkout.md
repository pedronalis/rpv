# Artefatos Cargo separados por checkout

Em 09/11/2026, duas candidatas usaram `target/fase3-build`. A de imagem
incorporou um shader OSD com quatro campos de `Screen`, embora a fonte HDR
fixada tivesse cinco. Os testes CPU e o build passaram; a comparação dos SPVs
impediu a promoção. Esse binário não foi executado na GPU.

A recompilação em destinos novos e exclusivos produziu os 47 SPVs usados pelo
player byte-idênticos aos históricos. As 101 fontes GPU comparadas também
permaneceram iguais. Os artefatos rejeitados e os novos ficaram separados em
`target/phase3-8/guin14-investigation-20261109/downstream-read-ahead/`.

O guard define agora seu destino padrão a partir do caminho real do checkout,
reconhecendo o arquivo `.git` de worktrees. Subdiretórios e aliases por symlink
usam o mesmo destino; checkouts distintos recebem destinos diferentes.
Overrides explícitos continuam permitidos e precisam ser exclusivos. Invoque o
guard no checkout da compilação; se o script faz `cd` para outro checkout, ele
precisa declarar o destino exclusivo, pois o guard não infere esse `cd` interno.

O produtor e o coletor precisam usar o mesmo destino efetivo. O coletor destas
candidatas recusa o antigo target compartilhado, verifica a origem do arquivo
`.d` e exige que seus SPVs pertençam ao destino exclusivo. Um build verde não
substitui a conferência do binário e de seus dados gerados.

A regressão do destino compartilhado falhou antes da correção. Os quatro casos
(checkouts, subdiretórios, symlinks e override) e os testes de concorrência
passaram depois: 120 testes Python afetados, revisão independente sem
bloqueadores. Comando do guard:

```sh
python3 scripts/cpu-proof-guard.py --heavy -- \
  python3 -m unittest discover -s scripts -p test_cpu_proof_guard.py
```

O oráculo production antigo continua pertencendo ao checker histórico. Os
novos players exigem capturas e timing com seus próprios SHAs; reaproveitar
proveniência de fontes/shaders não transforma uma execução antiga em nova.
