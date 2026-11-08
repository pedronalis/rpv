# Test data

Normal tests are self-contained; external oracle commands are documented in `docs/testing-external-corpora.md`.

The four small MOV fixtures were generated locally in the approved DeepSeek task 30, using FFmpeg prores_ks at 64x48, two frames each. Profiles 422/4444 and top/bottom-first interlace are retained byte-for-byte from commit 1a2648b. To restore the exact bytes: git show 1a2648b:crates/rpv-prores/tests/data/<name> > <name>.


```text
f1d87f8405b57386beb5294110e01894a26c5b308cf43970cf5bbbe4a9f3b3f9  interlaced-bff.mov (2353 bytes)
36b74a9ac70feea7f6759dc109ce2921f9862da3366ffeea789e1ca9b964835b  interlaced-tff.mov (2353 bytes)
130676f7819389de4ca809e96aa829531c6197a7df71bd1d8157756507c6ec13  prores-422.mov (2017 bytes)
1649a7d49f9f8007416bb1ee35f94d10a8144e51970c31fcbe170eb735e79ac6  prores-4444.mov (13100 bytes)
```
