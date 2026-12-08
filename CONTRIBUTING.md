# Contributing to rpv

[English](#english) · [Português](#português)

<a id="english"></a>

Contributions, bug reports, and Pull Requests are welcome. Because `rpv` uses a Source-Available license ([LICENSE](LICENSE)) rather than an open-source license, please read both the technical rules and the contribution grant below before opening a Pull Request.

## Reporting bugs

When opening an issue, include what is needed to reproduce the problem:

- Operating system and version (Windows 10/11 or Linux distro and compositor).
- Graphics card and driver version.
- Container, video codec, audio codec, and subtitle format if the issue happens on a specific file.
- Terminal output (Linux), `%LOCALAPPDATA%\rpv\log.txt` (Windows player), or `%TEMP%\rpv-setup.log` (Windows installer).

## Opening a Pull Request

1. Fork `pedronalis/rpv` on GitHub and work on a focused branch.
2. Keep changes scoped to one problem or feature, without unrelated rewrites.
3. Run the relevant test suite (`cargo test --locked -p rpv-text -p rpv-setup -p rpv --lib`) and, when touching packaging or site files, `python3 scripts/check-release-metadata.py`. Make sure everything passes without new warnings.
4. If you add or change interface copy, update all four languages (`pt`, `en`, `zh`, `ja`).
5. **No third-party restoration code, shaders, or model weights.** Video restoration and motion analysis in `rpv` run on in-house Rust code and WGSL shaders. Do not submit external restoration pipelines, shaders, models, or new third-party dependencies for image processing.

## Contribution license grant

By submitting a Pull Request, patch, or code suggestion to `pedronalis/rpv`, you confirm that:

1. You own the work you submit or have the legal right to submit it under these terms.
2. You grant Pedro Guina Saltareli a perpetual, worldwide, non-exclusive, royalty-free, irrevocable copyright and patent license to use, modify, reproduce, distribute, sublicense, and relicense your contribution as part of `rpv` (including future releases under this license or another license).
3. Submitting a contribution does not grant you any rights to redistribute or ship `rpv` outside the permissions in [LICENSE](LICENSE).

---

<a id="português"></a>

Relatos de erro e Pull Requests são bem-vindos. Como o `rpv` usa uma licença Source-Available ([LICENSE](LICENSE)) e não uma licença open-source, leia as regras técnicas e o termo de contribuição abaixo antes de enviar código.

## Como relatar erros

Ao abrir uma issue, inclua os dados para reproduzir o problema:

- Sistema operacional e versão (Windows 10/11 ou distribuição Linux e compositor).
- Placa de vídeo e versão do driver.
- Contêiner, codec de vídeo, áudio e formato de legenda quando acontecer em um arquivo específico.
- Saída do terminal (Linux), `%LOCALAPPDATA%\rpv\log.txt` (player no Windows) ou `%TEMP%\rpv-setup.log` (instalador no Windows).

## Como enviar um Pull Request

1. Faça o fork de `pedronalis/rpv` no GitHub e trabalhe em uma branch dedicada.
2. Mantenha o diff focado em um único problema ou melhoria, sem refatorações fora de escopo.
3. Rode os testes (`cargo test --locked -p rpv-text -p rpv-setup -p rpv --lib`) e, quando mexer em empacotamento ou no site, `python3 scripts/check-release-metadata.py`. Garanta que tudo passe sem novos avisos.
4. Se alterar ou criar textos de interface, atualize os quatro idiomas (`pt`, `en`, `zh`, `ja`).
5. **Sem código, shaders ou pesos de terceiros para restauração.** A restauração de imagem e a análise de movimento do `rpv` rodam em código próprio em Rust e shaders WGSL. Não envie pipelines externos, shaders, modelos ou dependências de terceiros para processamento de imagem.

## Licença de contribuição

Ao enviar um Pull Request, patch ou sugestão de código para `pedronalis/rpv`, você confirma que:

1. É autor do código enviado ou tem direito legal de submetê-lo nestes termos.
2. Concede a Pedro Guina Saltareli uma licença perpétua, mundial, não exclusiva, gratuita e irrevogável de direitos autorais e patentes para usar, modificar, reproduzir, distribuir e relicenciar a contribuição dentro do `rpv` (em versões atuais ou futuras, sob esta ou outra licença).
3. O envio da contribuição não concede direitos para redistribuir o `rpv` fora das permissões descritas em [LICENSE](LICENSE).
