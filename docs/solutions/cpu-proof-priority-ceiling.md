# Prioridade herdada nas provas CPU

Durante a comparação Hi10p de09/11/2026, a unidade começou em nice19, mas a FFmpeg apareceu em nice9. O usuário permite elevar prioridade via RLIMIT_NICE39; definir apenas `Nice=19` não impede o descendente de mudar o próprio valor.

A unidade privada de `scripts/cpu-proof-guard.py` agora também define `LimitNICE=1`: o valor é o limite bruto do Linux, equivalente ao mínimo nice19. Processo, thread e neto tentam nice9 em um teste real, recebemEPERM e mantêm19. CPU/afinidade/memória, arbitragem, cancelamento e políticaRT permanecem iguais. Um experimento adicional com RTPRIO0 foi rejeitado porque impedia os três testes reais RR1 dos compositores.

A observação inicial mediu os wrappersGNUtime. RSS/Threads desses wrappers não são recursos do decoder. A prova passou a registrar `/proc/exe`, hash, start_ticks, parentesco por todos os threads e cgroup dos executáveis efetivos. A prioridade não muda os hashes de pixels, mas entra na descrição do ambiente e da medida de desempenho.

Antes de promover um helper, comparar seus bytes ao commit revisado, parar os quatro waiters próprios, preservar metadados antigos e verificar o grafo inteiro dos novos pins. O rearme exige promoção concluída, hashes atualizados e a versão nova do manifesto. Uma prova interrompida75 não ganha crédito deEOF; linhasCSV cortadas pelo sinal ficam preservadas fora da contagem de quadros completos.

Evidência: `target/phase3-8/guin14-investigation-20261109/priority-ceiling/`. Fonte nova do guard:18 testes; fase3:57; fase7:69; áudio na main:26. Smoke da FFmpeg real:24/24quadros iguais. Promoção:1.531pins, players intactos. Comandos:

```sh
python3 scripts/cpu-proof-guard.py --heavy -- \
  python3 -m unittest discover -s scripts -p test_cpu_proof_guard.py
```
