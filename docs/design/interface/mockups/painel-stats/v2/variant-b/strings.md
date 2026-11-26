# Strings, variant B (pipeline)

Reused from `Msg` in `crates/rpv/src/ui/text.rs`: Interpolation, Screen, Anime, Camera, Bits.

| key | pt | en | zh | ja |
|---|---|---|---|---|
| decode (new) | Decodificação | Decoding | 解码 | デコード |
| restore (new) | Restauração | Restoration | 修复 | 修復 |
| interp (Msg::Interpolation) | Interpolação | Interpolation | 插帧 | フレーム補間 |
| screen (Msg::Screen) | Tela | Display | 显示器 | ディスプレイ |
| anime (Msg::Anime) | Anime | Anime | 动画 | アニメ |
| camera (Msg::Camera) | Câmera | Camera | 运镜 | カメラワーク |
| bits (Msg::Bits) | {} bits | {} bits | {} 位 | {} ビット |
| invented (new) | {} inventados/s | {} invented/s | 插入 {} 帧/秒 | 生成 {} 枚/秒 |
| late (new) | {} atrasados | {} late | 延迟 {} | 遅延 {} |
| missed refreshes (new) | {} perdidas | {} missed | 丢失 {} | 欠落 {} |
| interp off, reason (new) | cede à restauração 2x | yields to 2x restoration | 让位于 2x 修复 | 2x 修復を優先 |
| 2x fell back (new) | 2x não deu conta | 2x couldn’t keep up | 2x 跟不上 | 2x は追いつけず |

Numbers follow `UiLang::decimal`: 23,976 / 3,7 ms in pt; 23.976 / 3.7 ms in en, zh, ja.
