Small upstream FATE samples copied from the approved local corpus: bear.ogv (Theora/Vorbis) and videotest.ogv (VP8). Original corpus paths: target/fate/ogg; upstream sample collection: https://fate-suite.ffmpeg.org/ogg/ . In each file the first three video packets have key flags true, false, false in the FFmpeg bridge. They cover granule markers that disagree with packet frame headers and VP8's zero-valued intra bit.

SHA-256:

- `bear.ogv`: `c6281b645fc9ddcba7ecc8eb16c525758cec498de9645a5e6be44f6a8962ce57`
- `videotest.ogv`: `64e929dd52a598df7bae6f273b35c9602875fc69b2684a41a48c4fb3b61c9069`
