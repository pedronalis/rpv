# Test data

Normal tests are self-contained; external oracle commands are documented in `docs/testing-external-corpora.md`.

The six small DNxHR MOV fixtures were generated locally in the approved DeepSeek task 31 at 320x240, two frames each, and retained byte-for-byte from 589d474. Restore exact bytes with git show 589d474:crates/rpv-dnxhd/tests/data/<name> > <name>. The three larger DNxHD fixtures are external opt-in data; restore dnxhd-10bit.mov, interlaced-tff.mov and interlaced-bff.mov with the same command into target/native-video-fixtures/dnxhd/ at the repository root. They are intentionally absent from the normal test data tree.


```text
909b282c919df0d92d81d719ac6ce79b31b79d1640e266d84044dd264a06ff79  dnxhr-444-gbr.mov (131864 bytes)
9734a6ab1bce02b23348d9e0e0ba4d7b57cf047107c51367b2342127cf4560cd  dnxhr-444.mov (131864 bytes)
b61a6bc71cf0dc9240f4c36e76923018a1c0f5e3ab0960e37dc4d1f80dbb793b  dnxhr-hq.mov (66328 bytes)
8130c619a61cc54826978d53e17d80b231a7e0c47aece8e0262f83f937b95b91  dnxhr-hqx.mov (66328 bytes)
921474880571eefc0f5f0f9ed054b94a9658bfe4d6847053a0563594b6ae0a14  dnxhr-lb.mov (17176 bytes)
5fb91889a46ce53533e55705f7d9c57b52fb3583392632620aab7163791efce6  dnxhr-sq.mov (41752 bytes)
```
