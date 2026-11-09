# Prioridade herdada nas provas CPU

Durante a comparação Hi10p de 09/11/2026, a unidade começou em nice 19, mas a FFmpeg apareceu em nice 9. O limite herdado era RLIMIT_NICE 39; definir apenas `Nice=19` não impede um descendente de elevar a própria prioridade. Essa hipótese foi reproduzida em um teste, mas não explicava a FFmpeg.

A unidade privada de `scripts/cpu-proof-guard.py` agora também define `LimitNICE=1`: o valor é o limite bruto do Linux, equivalente ao mínimo nice19. Processo, thread e neto tentam nice9 em um teste real, recebemEPERM e mantêm19. CPU/afinidade/memória, arbitragem, cancelamento e políticaRT permanecem iguais. Um experimento adicional com RTPRIO0 foi rejeitado porque impedia os três testes reais RR1 dos compositores.

A observação inicial mediu os wrappersGNUtime. RSS/Threads desses wrappers não são recursos do decoder. A prova passou a registrar `/proc/exe`, hash, start_ticks, parentesco por todos os threads e cgroup dos executáveis efetivos. A prioridade não muda os hashes de pixels, mas entra na descrição do ambiente e da medida de desempenho.

Antes de promover um helper, comparar seus bytes ao commit revisado, parar os quatro waiters próprios, preservar metadados antigos e verificar o grafo inteiro dos novos pins. O rearme exige promoção concluída, hashes atualizados e a versão nova do manifesto. Uma prova interrompida75 não ganha crédito deEOF; linhasCSV cortadas pelo sinal ficam preservadas fora da contagem de quadros completos.

Evidência: `target/phase3-8/guin14-investigation-20261109/priority-ceiling/`. Fonte nova do guard:18 testes; fase3:57; fase7:69; áudio na main:26. Smoke da FFmpeg real:24/24quadros iguais. Promoção:1.531pins, players intactos. Comandos:

```sh
python3 scripts/cpu-proof-guard.py --heavy -- \
  python3 -m unittest discover -s scripts -p test_cpu_proof_guard.py
```

A observação posterior separou os mecanismos: a FFmpeg continuou em nice9 mesmo com limite1 eCapEff0. OAnanicyroot tem regra paraffmpeg/Heavy_CPU/nice9. Em33amostras controladas, executáveis deSHAidêntico e mesmo cgroup/limite tiveram NI19/9 no caminho padrão versus sóNI19 na cópia privada. Isso sustenta ajuste externo associado ao nome; o teto limita autoelevação, não umdaemonprivilegiado. Documentação primária das regras: https://github.com/CachyOS/ananicy-rules eREADME instalado em/usr/share/doc/ananicy-cpp/README.md.

Não alterar o serviço global para uma prova. Usar somente cópia privada byte-idêntica, com origem/caminho/hash pinados, e observar todos osTIDs durante a execução. O smoke de24quadros era curto demais para detectar o ajuste externo e provava somente saída idêntica/exit0. A rotaFATE hardcoded também precisa usar o seletor do oráculo; não corrigir só o caminho deperf nem atribuir nice19 a oráculos antigos sem observação.
