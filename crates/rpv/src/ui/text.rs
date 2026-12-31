//! The interface language.

/// A language the interface speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiLang {
    #[default]
    Pt,
    En,
    Zh,
    Ja,
}

impl UiLang {
    /// `pt`, `en`, `zh` or `ja`, as `--ui-lang` and `ui-lang` write it.
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "pt" => Some(Self::Pt),
            "en" => Some(Self::En),
            "zh" => Some(Self::Zh),
            "ja" => Some(Self::Ja),
            _ => None,
        }
    }

    /// The code [`UiLang::parse`] reads.
    pub fn code(self) -> &'static str {
        ["pt", "en", "zh", "ja"][self as usize]
    }

    /// The four languages in order.
    pub const ALL: [UiLang; 4] = [Self::Pt, Self::En, Self::Zh, Self::Ja];

    /// The language of a POSIX or BCP 47 locale such as `pt_BR.UTF-8` or `pt-BR`; English for any other.
    pub fn from_locale(locale: &str) -> Self {
        let code = locale
            .split(['_', '.', '@', '-'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        Self::parse(&code).unwrap_or(Self::En)
    }

    /// The desktop's language: POSIX env vars first, then Windows user locale when unset.
    pub fn from_env() -> Self {
        system_locale().map_or(Self::En, |value| Self::from_locale(&value))
    }

    /// System families for the characters the interface typeface lacks, the closest first:
    /// Japanese forms of the Han characters unless the interface speaks Chinese. Includes native
    /// Windows CJK families alongside Noto CJK.
    pub fn cjk_families(self) -> [&'static str; 8] {
        match self {
            Self::Zh => [
                "Noto Serif CJK SC",
                "Noto Sans CJK SC",
                "Microsoft YaHei UI",
                "Microsoft YaHei",
                "SimHei",
                "Noto Serif CJK JP",
                "Noto Sans CJK JP",
                "Yu Gothic UI",
            ],
            _ => [
                "Noto Serif CJK JP",
                "Noto Sans CJK JP",
                "Yu Gothic UI",
                "Meiryo",
                "Noto Serif CJK SC",
                "Noto Sans CJK SC",
                "Microsoft YaHei UI",
                "SimHei",
            ],
        }
    }

    /// The language's own name, as the interface-language row shows it.
    pub fn endonym(self) -> &'static str {
        ["Português", "English", "简体中文", "日本語"][self as usize]
    }

    /// What goes before an episode number: "第" in Chinese and Japanese.
    pub fn episode_prefix(self) -> Option<&'static str> {
        matches!(self, Self::Zh | Self::Ja).then_some("第")
    }

    /// `value` with up to `places` decimals and no trailing zeros, with the language's
    /// decimal mark: 23.976 as "23,976" in Portuguese and "23.976" in the others.
    pub fn decimal(self, value: f64, places: usize) -> String {
        let text = format!("{value:.places$}");
        let text = if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.')
        } else {
            &text
        };
        if self == Self::Pt {
            text.replace('.', ",")
        } else {
            text.to_owned()
        }
    }

    /// `count` in groups of three: "1.204" in Portuguese, "1,204" in the others.
    pub fn grouped(self, count: u64) -> String {
        let mark = if self == Self::Pt { '.' } else { ',' };
        let digits = count.to_string();
        let mut out = String::with_capacity(digits.len() + digits.len() / 3);
        for (i, digit) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(mark);
            }
            out.push(digit);
        }
        out
    }
}

/// Every text of the interface in each language, in the order of [`UiLang`]: Portuguese,
/// English, Chinese, Japanese. A text with `{}` takes one value through [`Msg::fill`].
macro_rules! messages {
    ($($name:ident => [$pt:expr, $en:expr, $zh:expr, $ja:expr],)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Msg { $($name,)* }

        impl Msg {
            pub const ALL: &'static [Msg] = &[$(Msg::$name,)*];

            pub fn text(self, lang: UiLang) -> &'static str {
                let texts: [&'static str; 4] = match self { $(Msg::$name => [$pt, $en, $zh, $ja],)* };
                texts[lang as usize]
            }
        }
    };
}

messages! {
    // Sections of the settings.
    Languages => ["Idiomas", "Languages", "语言", "言語"],
    Picture => ["Imagem", "Picture", "画面", "映像"],
    Motion => ["Movimento", "Motion", "运动", "動き"],
    Subtitles => ["Legenda", "Subtitles", "字幕", "字幕"],
    Playback => ["Reprodução", "Playback", "播放", "再生"],
    // The picture ladder and the network's kinds.
    Original => ["Original", "Original", "原始", "オリジナル"],
    Basic => ["Básica", "Basic", "基础", "基本"],
    Debanded => ["Sem faixas", "Debanded", "去色带", "バンディング除去"],
    Restored => ["Restaurada", "Restored", "修复", "修復"],
    Redrawn => ["Redesenhada", "Redrawn", "重绘", "超解像"],
    Anime => ["Anime", "Anime", "动画", "アニメ"],
    Film => ["Filme", "Film", "电影", "映画"],
    RememberFolder => ["Lembrar para esta pasta", "Remember for this folder", "记住此文件夹", "このフォルダで記憶"],
    RememberedFolder => ["Lembrado · {}", "Remembered · {}", "已记住 · {}", "記憶済み · {}"],
    // The motion ladder.
    Light => ["Leve", "Light", "轻度", "軽め"],
    Camera => ["Câmera", "Camera", "运镜", "カメラワーク"],
    Full => ["Completa", "Full", "完整", "完全"],
    FullMasc => ["Completo", "Full", "完整", "完全"],
    // Rows of the settings.
    UiLanguage => ["Idioma da interface", "Interface language", "界面语言", "表示言語"],
    PreferredAudio => ["Áudio preferido", "Preferred audio", "首选音频", "優先する音声言語"],
    PreferredSubtitles => ["Legenda preferida", "Preferred subtitles", "首选字幕", "優先する字幕言語"],
    EdgeUpscaling => ["Ampliação de contorno", "Edge upscaling", "边缘放大", "エッジ適応拡大"],
    HdrOutput => ["Saída HDR", "HDR output", "HDR 输出", "HDR 出力"],
    HardwareDecoding => ["Decodificar pela placa", "Hardware decoding", "硬件解码", "ハードウェアデコード"],
    Pacing => ["Ritmo", "Frame pacing", "显示同步", "フレームペーシング"],
    DropRepeated => ["Remover quadros repetidos", "Drop repeated frames", "去除重复帧", "逆テレシネ"],
    Deinterlace => ["Desentrelaçar", "Deinterlace", "反交错", "インターレース解除"],
    SteadyStill => ["Estabilizar câmera parada", "Steady still camera", "稳定静止镜头", "静止カメラ安定化"],
    Size => ["Tamanho", "Size", "大小", "サイズ"],
    Position => ["Posição", "Position", "位置", "位置"],
    Autoplay => ["Próximo automático", "Autoplay next episode", "自动播放下一集", "次の話を自動再生"],
    Resume => ["Retomar de onde parou", "Resume where you left off", "从上次位置继续", "続きから再生"],
    ClickPause => ["Pausar ao clicar no vídeo", "Click video to pause", "点击画面暂停", "画面クリックで一時停止"],
    AutoUpdate => ["Atualização automática", "Auto-update", "自动更新", "自動アップデート"],
    VersionLabel => ["Versão", "Version", "版本", "バージョン"],
    UpdateAvailable => ["Nova versão {} · Atualizar", "New version {} · Update", "新版本 {} · 更新", "新バージョン {} · 更新"],
    UpdateDownloading => ["Baixando {}", "Downloading {}", "正在下载 {}", "ダウンロード中 {}"],
    UpdateDownloadingPlain => ["Baixando {}", "Downloading {}", "正在下载 {}", "ダウンロード中 {}"],
    UpdateInstalling => ["Atualizando…", "Updating…", "正在更新…", "更新中…"],
    UpdateFailed => ["Falhou · Tentar de novo", "Failed · Retry", "失败 · 重试", "失敗 · 再試行"],
    UpdateCheck => ["Procurar atualização", "Check for updates", "检查更新", "アップデートを確認"],
    UpdateChecking => ["Verificando…", "Checking…", "正在检查…", "確認中…"],
    UpdateUpToDate => ["Atualizado", "Up to date", "已是最新", "最新です"],
    UpdateManaged => ["Gerenciado pelo pacote", "Managed by package", "由安装包管理", "パッケージ管理"],
    UpdateReady => ["Nova versão {}", "Version {} ready", "新版本 {}", "新バージョン {}"],
    UpdateAction => ["Atualizar", "Update", "更新", "更新"],
    UpdateRetry => ["Tentar de novo", "Retry", "重试", "再試行"],
    UpdateFailedShort => ["Falha ao atualizar", "Update failed", "更新失败", "更新に失敗"],
    UpdateErrNetwork => ["Sem conexão", "No connection", "无网络连接", "接続できません"],
    UpdateErrSignature => ["Assinatura inválida", "Invalid signature", "签名无效", "署名が無効"],
    UpdateErrChecksum => ["Arquivo corrompido", "Corrupted download", "文件已损坏", "ファイル破損"],
    UpdateErrServer => ["Servidor indisponível", "Server unavailable", "服务器不可用", "サーバー応答なし"],
    UpdateErrUnsupported => ["Pacote indisponível", "Build unavailable", "无可用安装包", "更新データなし"],
    UpdateErrDisk => ["Erro ao salvar", "Could not save", "保存失败", "保存できません"],
    // The subtitle looks.
    Style => ["Estilo", "Style", "样式", "スタイル"],
    LookDefault => ["Padrão", "Default", "默认", "標準"],
    LookClassic => ["Clássica", "Classic", "经典", "クラシック"],
    LookBlackBox => ["Caixa preta", "Black box", "黑底", "黒背景"],
    LookYellow => ["Amarelo", "Yellow", "黄色", "黄色"],
    NewStyle => ["Novo estilo", "New style", "新建样式", "新規スタイル"],
    CopyStyle => ["Copiar da legenda do episódio", "Copy from this episode's subtitles", "复制本集字幕样式", "この話の字幕スタイルをコピー"],
    Duplicate => ["Duplicar", "Duplicate", "复制", "複製"],
    Rename => ["Renomear", "Rename", "重命名", "名前を変更"],
    Delete => ["Apagar", "Delete", "删除", "削除"],
    ApplyStyled => ["Aplicar às estilizadas", "Apply to styled subtitles", "同时应用于特效字幕", "スタイル付き字幕に適用"],
    RememberFolderSub => ["Lembrar regra para esta pasta", "Remember rule for this folder", "记住此文件夹规则", "このフォルダのルールを記憶"],
    RememberedFolderSub => ["Pasta lembrada: {}", "Folder rule: {}", "已记住文件夹：{}", "フォルダ記憶：{}"],
    SubScaleRow => ["Escala", "Scale", "缩放", "倍率"],
    SubOffsetRow => ["Deslocamento", "Offset", "垂直偏移", "上下位置"],
    SubMarginsRow => ["Barras pretas", "Black bars", "黑边区域", "黒帯に表示"],
    SubHdrNitsRow => ["Brilho HDR", "HDR brightness", "HDR 亮度", "HDR 明るさ"],
    SubSecondaryRow => ["Secundária", "Secondary", "副字幕样式", "副字幕"],
    SubStripSdhRow => ["Filtro SDH", "SDH filter", "SDH 过滤", "SDH 除去"],
    SubAdjustHead => ["Ajustes", "Adjustments", "调整", "調整"],
    SubSecSame => ["Igual", "Same", "相同", "同じ"],
    SubSecSmaller => ["Menor", "Smaller", "较小", "小さめ"],
    SubSecSubtle => ["Discreta", "Subtle", "柔和", "控えめ"],
    SubPreviewSample => ["A legenda fica assim neste filme", "This is how subtitles look here", "字幕在此影片中的显示效果", "この動画での字幕プレビュー"],
    Font => ["Fonte", "Font", "字体", "フォント"],
    SearchFont => ["Buscar", "Search", "搜索", "検索"],
    Weight => ["Peso", "Weight", "粗细", "太さ"],
    Weight400 => ["400", "400", "400", "400"],
    Weight500 => ["500", "500", "500", "500"],
    Weight600 => ["600", "600", "600", "600"],
    Weight700 => ["700", "700", "700", "700"],
    BlurRow => ["Suavidade", "Blur", "模糊", "ぼかし"],
    Nits100 => ["100 nits", "100 nits", "100 尼特", "100 nit"],
    Nits150 => ["150 nits", "150 nits", "150 尼特", "150 nit"],
    Nits203 => ["203 nits", "203 nits", "203 尼特", "203 nit"],
    HalfBox => ["Meio", "Half", "半透明", "半透明"],
    Italic => ["Itálico", "Italic", "斜体", "斜体"],
    Color => ["Cor", "Color", "颜色", "色"],
    OutlineRow => ["Contorno", "Outline", "描边", "縁取り"],
    OutlineColor => ["Cor do contorno", "Outline color", "描边颜色", "縁取りの色"],
    ShadowRow => ["Sombra", "Shadow", "阴影", "影"],
    Background => ["Fundo", "Background", "背景", "背景"],
    // Choices.
    OnMasc => ["Ligado", "On", "开", "オン"],
    OffMasc => ["Desligado", "Off", "关", "オフ"],
    OnFem => ["Ligada", "On", "开", "オン"],
    OffFem => ["Desligada", "Off", "关", "オフ"],
    Auto => ["Auto", "Auto", "自动", "自動"],
    Never => ["Nunca", "Never", "从不", "使用しない"],
    Nearest => ["Mais próximo", "Nearest", "最近帧", "最近傍"],
    Small => ["Pequeno", "Small", "小", "小"],
    Medium => ["Médio", "Medium", "中", "中"],
    Large => ["Grande", "Large", "大", "大"],
    Bottom => ["Embaixo", "Bottom", "底部", "下"],
    Top => ["Em cima", "Top", "顶部", "上"],
    AutoplayOn => ["Ligado · 10 s", "On · 10 s", "开 · 10 秒", "オン · 10 秒"],
    BandsOnly => ["Só faixas", "Bands only", "仅去色带", "バンディングのみ"],
    Regular => ["Normal", "Regular", "常规", "標準"],
    Bold => ["Negrito", "Bold", "粗体", "太字"],
    NoneMasc => ["Nenhum", "None", "无", "なし"],
    NoneFem => ["Nenhuma", "None", "无", "なし"],
    Thin => ["Fino", "Thin", "细", "細"],
    Thick => ["Grosso", "Thick", "粗", "太"],
    Soft => ["Suave", "Soft", "柔和", "弱め"],
    Strong => ["Forte", "Strong", "强", "強め"],
    BoxBackground => ["Caixa", "Box", "底框", "ボックス"],
    // The episode header, the bar and the next episode.
    EpisodeOf => ["de {}", "of {}", "集 · 共 {} 集", "話・全{}話"],
    EndsAt => ["termina {}", "ends {}", "{} 结束", "{} 終了"],
    Next => ["Próximo", "Next", "下一集", "次回"],
    // Notices.
    NotSaved => ["Configurações não salvas", "Settings not saved", "设置未保存", "設定を保存できませんでした"],
    NotApplied => ["Configuração não aplicada", "Setting not applied", "设置未生效", "設定を適用できませんでした"],
    CannotOpen => ["Não foi possível abrir o arquivo", "Could not open file", "无法打开文件", "ファイルを開けませんでした"],
    DolbyVision => ["Dolby Vision", "Dolby Vision", "杜比视界", "Dolby Vision"],
    DolbyVisionProfile5 => ["Sem suporte", "Unsupported", "不支持", "非対応"],
    DolbyVisionProfile5Detail => ["Perfil 5 · cores podem ficar erradas", "Profile 5 · colors may look wrong", "Profile 5 · 色彩可能异常", "プロファイル 5 · 色が異常になる場合があります"],
    Unavailable => ["Indisponível", "Unavailable", "不可用", "利用不可"],
    Audio => ["Áudio", "Audio", "音频", "音声"],
    AudioFallback => ["Áudio alternativo", "Alternate audio", "备用音频", "代替音声"],
    NoAudio => ["Sem áudio", "No audio", "无音频", "音声なし"],
    NoSubtitles => ["Sem legenda", "No subtitles", "无字幕", "字幕なし"],
    SecondarySubtitle => ["Legenda secundária", "Secondary subtitle", "副字幕", "副字幕"],
    AudioIn => ["Áudio em {}", "{} audio", "{}音频", "{}音声"],
    SubtitlesIn => ["Legenda em {}", "{} subtitles", "{}字幕", "{}字幕"],
    Volume => ["Volume", "Volume", "音量", "音量"],
    Speed => ["Velocidade", "Speed", "倍速", "再生速度"],
    FitTitle => ["Ajustando à sua placa", "Fitting to your graphics card", "正在适配你的显卡", "グラフィックカードに合わせています"],
    FitNote => ["Só desta vez.", "Just this once.", "仅此一次。", "今回だけです。"],
    Muted => ["Mudo", "Muted", "静音", "ミュート"],
    SeekMinutes => ["{} min", "{} min", "{} 分钟", "{} 分"],
    SeekSeconds => ["{} s", "{} s", "{} 秒", "{} 秒"],
    // Tracks and information.
    Track => ["Faixa {}", "Track {}", "轨道 {}", "トラック {}"],
    NoTracks => ["Sem faixas de áudio ou legenda", "No audio or subtitle tracks", "没有音轨或字幕轨道", "音声・字幕トラックがありません"],
    TagForced => ["Forçada", "Forced", "强制", "強制"],
    TagSdh => ["SDH", "SDH", "SDH", "SDH"],
    TagDialogue => ["Só falas", "Dialogue only", "仅对白", "台詞のみ"],
    TagDub => ["Da dublagem", "For the dub", "配音版", "吹替用"],
    TagSigns => ["Placas e músicas", "Signs & songs", "标牌与歌曲", "看板・歌"],
    TagCommentary => ["Comentário", "Commentary", "评论音轨", "コメンタリー"],
    ExternalFile => ["Arquivo externo", "External file", "外部文件", "外部ファイル"],
    RegionBrazil => ["Brasil", "Brazil", "巴西", "ブラジル"],
    RegionPortugal => ["Portugal", "Portugal", "葡萄牙", "ポルトガル"],
    RegionLatinAmerica => ["América Latina", "Latin America", "拉丁美洲", "ラテンアメリカ"],
    RegionSpain => ["Espanha", "Spain", "西班牙", "スペイン"],
    RegionCanada => ["Canadá", "Canada", "加拿大", "カナダ"],
    RegionFrance => ["França", "France", "法国", "フランス"],
    RegionUk => ["Reino Unido", "UK", "英国", "イギリス"],
    RegionUs => ["EUA", "US", "美国", "アメリカ"],
    ScriptSimplified => ["simplificado", "Simplified", "简体", "簡体字"],
    ScriptTraditional => ["tradicional", "Traditional", "繁体", "繁体字"],
    Channels => ["{} canais", "{} channels", "{} 声道", "{} チャンネル"],
    File => ["Arquivo", "File", "文件", "ファイル"],
    Video => ["Vídeo", "Video", "视频", "ビデオ"],
    Screen => ["Tela", "Display", "显示器", "ディスプレイ"],
    FramesPerSecond => ["{} quadros/s", "{} fps", "{} 帧/秒", "{} fps"],
    Bits => ["{} bits", "{} bits", "{} 位", "{} ビット"],
    DecodedOnCard => ["decodificado na placa de vídeo", "decoded on the graphics card", "显卡解码", "GPU でデコード"],
    DecodedOnProcessor => ["decodificado no processador", "decoded on the processor", "处理器解码", "CPU でデコード"],
    PerFrame => ["{} por quadro", "{} per frame", "每帧 {} 次", "1 フレームに {} 回"],
    MissedFrame => ["{} quadro perdido", "{} missed frame", "丢失 {} 帧", "{} フレーム欠落"],
    MissedFrames => ["{} quadros perdidos", "{} missed frames", "丢失 {} 帧", "{} フレーム欠落"],
    // The stats overlay (`i`): the picture's stages, their counts and why a stage is off.
    Decoding => ["Decodificação", "Decoding", "解码", "デコード"],
    Active => ["ativa", "active", "运行中", "有効"],
    UsingMode => ["usando {}", "using {}", "使用{}", "{}を使用中"],
    RotatedVideo => ["vídeo girado", "rotated video", "视频已旋转", "回転動画"],
    UnsupportedFormat => ["formato sem limpeza", "format without cleanup", "此格式不支持修复", "この映像形式は非対応"],
    InventedPerSecond => ["{} inventados/s", "{} invented/s", "插入 {} 帧/秒", "生成 {} 枚/秒"],
    InterpStep => ["passo 1/{}", "1/{} rate", "1/{} 帧率", "1/{} レート"],
    OnlyInPans => ["só em panorâmica", "only in pans", "仅在镜头平移时", "パン時のみ"],
    DisplaySyncLocked => ["trava V-Sync {}", "V-Sync lock {}", "垂直同步锁定 {}", "V-Sync 同期 {}"],
    DisplaySyncUnlocked => ["V-Sync livre", "V-Sync unlocked", "垂直同步未锁定", "V-Sync 未同期"],
    DisplaySyncOversample => ["oversample", "oversample", "过采样", "オーバーサンプリング"],
    LatePairs => ["{} atrasados", "{} late", "延迟 {}", "遅延 {}"],
    MissedRefreshes => ["{} perdidas", "{} missed", "丢失 {}", "欠落 {}"],
    YieldsToNetwork => ["a placa não aguentou as duas", "the card couldn’t run both", "显卡无法同时运行两者", "GPU が両方を処理できず"],
    YieldsToRestoration => ["{} não cabe com a restauração", "{} doesn’t fit beside restoration", "{} 无法与修复同时运行", "{}は修復と同時に使えません"],
    CouldNotKeepUp => ["{} não deu conta", "{} couldn’t keep up", "{} 跟不上", "{} は追いつけず"],
    CouldNotKeepUpPlain => ["não deu conta", "couldn’t keep up", "跟不上", "追いつけず"],
    EngineFailed => ["erro no motor gráfico", "graphics engine error", "图形引擎出错", "描画エンジンでエラー"],
    SelfTestFailed => ["falhou no autoteste da placa", "failed the card’s self-test", "显卡自检未通过", "GPU の自己診断に失敗"],
    NoOpticalFlow => ["placa sem fluxo óptico", "no optical flow on this card", "显卡不支持光流", "GPU がオプティカルフロー非対応"],
    EngineUnsupported => ["sem suporte nesta placa", "not supported on this card", "此显卡不支持", "この GPU では非対応"],
    Preparing => ["preparando", "preparing", "准备中", "準備中"],
    ImageQualityOff => ["qualidade de imagem desligada", "image quality off", "画质增强已关闭", "画質向上がオフ"],
    NoVideoDecode => ["placa sem Vulkan Video", "no Vulkan Video on this card", "显卡不支持 Vulkan Video", "GPU が Vulkan Video 非対応"],
    NoFloatImages => ["placa sem imagem de ponto flutuante", "no float images on this card", "显卡不支持浮点图像", "GPU が浮動小数点画像に非対応"],
    ModelMissing => ["modelo ausente", "model missing", "缺少模型", "モデルがありません"],
    HdrVideo => ["vídeo HDR", "HDR video", "HDR 视频", "HDR 映像"],
    ContentUnknown => ["conteúdo não identificado", "content not identified", "未识别内容类型", "内容を判別できず"],
    NoDamage => ["sem dano de compressão", "no compression damage", "无压缩损伤", "圧縮劣化なし"],
    NoInt8 => ["placa sem int8", "no int8 on this card", "显卡不支持 int8", "GPU が int8 非対応"],
    NoVideoMemory => ["sem memória de vídeo", "out of video memory", "显存不足", "VRAM 不足"],
    InterpUnavailable => ["movimento indisponível", "motion unavailable", "运动不可用", "動きは利用不可"],
    InterpLight => ["interpolação leve", "light interpolation", "轻度插帧", "軽めのフレーム補間"],
    InterpCamera => ["interpolação da câmera", "camera interpolation", "运镜插帧", "カメラワークのフレーム補間"],
    InterpFull => ["interpolação completa", "full interpolation", "完整插帧", "完全なフレーム補間"],
    // The start screen.
    Open => ["Abrir", "Open", "打开", "開く"],
    DragHere => ["Arraste um vídeo ou uma pasta para cá", "Drag a video or a folder here", "将视频或文件夹拖到这里", "動画かフォルダをここにドラッグ"],
    OpenFile => ["Abrir arquivo", "Open file", "打开文件", "ファイルを開く"],
    FileFilterMedia => ["Mídia", "Media", "媒体文件", "メディア"],
    FileFilterAll => ["Todos os arquivos", "All files", "所有文件", "すべてのファイル"],
    DropToWatch => ["Solte para assistir", "Drop to watch", "松开即可播放", "ドロップして再生"],
    // Wave 1B: keep-open, smart home, audio mode, chips, notices, shortcuts modal.
    KeepOpen => ["Manter janela aberta no fim", "Keep window open at end", "播放结束时保持窗口打开", "終了時に閉じない"],
    UpNext => ["A seguir", "Up next", "下一集", "次のエピソード"],
    AudioOnly => ["Somente áudio", "Audio only", "仅音频", "音声のみ"],
    Loop => ["Repetição", "Loop", "循环播放", "リピート"],
    Aspect => ["Proporção", "Aspect ratio", "画面比例", "アスペクト比"],
    AspectAuto => ["Automática", "Auto", "自动", "自動"],
    AbCompare => ["Comparação A/B", "A/B compare", "A/B 对比", "A/B 比較"],
    Screenshot => ["Captura", "Screenshot", "截图", "スクリーンショット"],
    Saved => ["Salva", "Saved", "已保存", "保存済み"],
    Overrides => ["Ajustes", "Overrides", "临时调整", "一時設定"],
    OverridesReset => ["Restaurados", "Reset", "已重置", "リセット"],
    ChipLoop => ["Repetir", "Loop", "循环", "リピート"],
    ChipOnTop => ["Topo", "On top", "置顶", "最前面"],
    ChipAb => ["A/B", "A/B", "A/B", "A/B"],
    ChipNight => ["Noite", "Night", "夜间", "ナイト"],
    NightMode => ["Modo noite", "Night mode", "夜间模式", "ナイトモード"],
    HelpGroupPlayback => ["Reprodução", "Playback", "播放", "再生"],
    HelpGroupNavigation => ["Navegação", "Navigation", "导航", "ナビゲーション"],
    HelpGroupAudioSub => ["Áudio e legenda", "Audio & subtitles", "音频与字幕", "音声と字幕"],
    HelpGroupImageMotion => ["Imagem e movimento", "Image & motion", "画面与运动", "映像と動き"],
    HelpGroupWindow => ["Janela e painéis", "Window & panels", "窗口与面板", "ウィンドウとパネル"],
    HelpPlayPause => ["Reproduzir / pausar", "Play / pause", "播放 / 暂停", "再生 / 一時停止"],
    HelpSpeed => ["Ajustar velocidade", "Adjust speed", "调整倍速", "再生速度を調整"],
    HelpLoop => ["Alternar repetição", "Toggle loop", "切换循环", "リピート切り替え"],
    HelpResetOverrides => ["Restaurar ajustes", "Reset overrides", "重置临时调整", "一時設定をリセット"],
    HelpSeekShort => ["Voltar / avançar 5 s", "Seek 5 s", "快退 / 快进 5 秒", "5 秒シーク"],
    HelpSeekLong => ["Avançar / voltar 1 min", "Seek 1 min", "快进 / 快退 1 分钟", "1 分シーク"],
    HelpFrameStep => ["Quadro anterior / próximo", "Previous / next frame", "上一帧 / 下一帧", "コマ戻し / コマ送り"],
    HelpChapter => ["Próximo capítulo / anterior", "Next / previous chapter", "下一章 / 上一章", "次 / 前のチャプター"],
    HelpPrevNext => ["Arquivo anterior / próximo", "Previous / next file", "上一文件 / 下一文件", "前後のファイル"],
    HelpVolume => ["Volume (até 150%)", "Volume (up to 150%)", "音量（最高 150%）", "音量（最大 150%）"],
    HelpMute => ["Alternar mudo", "Toggle mute", "静音切换", "ミュート切り替え"],
    HelpAudioCycle => ["Trocar faixa de áudio", "Cycle audio track", "切换音轨", "音声トラック切り替え"],
    HelpSubCycle => ["Trocar legenda / ocultar", "Cycle / hide subtitles", "切换 / 隐藏字幕", "字幕切り替え / 非表示"],
    HelpSubSecondary => ["Legenda secundária", "Secondary subtitle", "副字幕", "副字幕"],
    HelpSubDelay => ["Atraso da legenda", "Subtitle delay", "字幕延迟", "字幕ディレイ"],
    HelpSubJump => ["Pular entre legendas", "Jump between subtitles", "跳转到上/下句字幕", "前後の字幕へ移動"],
    HelpSubScale => ["Escala da legenda", "Subtitle scale", "字幕缩放", "字幕サイズ"],
    HelpSubOffset => ["Altura da legenda", "Subtitle offset", "字幕垂直位置", "字幕の高さ"],
    HelpAudioDelay => ["Atraso do áudio", "Audio delay", "音频延迟", "音声ディレイ"],
    HelpMotion => ["Trocar modo de movimento", "Cycle motion mode", "切换运动模式", "動きのモード切り替え"],
    HelpAbHold => ["Segurar para ver o original", "Hold to see the original", "按住查看原片", "押している間は原画"],
    HelpAbCurtain => ["Cortina A/B", "A/B curtain", "A/B 对比帘", "A/B カーテン"],
    HelpScreenshotClean => ["Captura limpa (PNG)", "Clean screenshot (PNG)", "纯净截图 (PNG)", "クリーンキャプチャ (PNG)"],
    HelpScreenshotSubs => ["Captura com legenda (PNG)", "Screenshot with subtitles", "带字幕截图 (PNG)", "字幕付きキャプチャ (PNG)"],
    HelpAspect => ["Alternar proporção", "Cycle aspect ratio", "切换画面比例", "アスペクト比切り替え"],
    HelpFullscreen => ["Tela cheia", "Fullscreen", "全屏", "全画面"],
    HelpHudPin => ["Fixar controles", "Pin controls", "固定控制栏", "操作バーを固定"],
    HelpOnTop => ["Sempre no topo", "Always on top", "窗口置顶", "常に最前面"],
    HelpTracks => ["Faixas de áudio e legenda", "Audio & subtitle tracks", "音轨与字幕面板", "音声・字幕トラック"],
    HelpStats => ["Informações", "Stats overlay", "统计信息", "統計情報"],
    HelpSettings => ["Configurações", "Settings", "设置", "設定"],
    HelpThisModal => ["Atalhos de teclado", "Keyboard shortcuts", "快捷键说明", "ショートカット一覧"],
    HelpEscape => ["Fechar painel / A/B", "Close panel / A/B", "关闭面板 / A/B", "パネル / A/B を閉じる"],
    HelpKeySpace => ["Espaço", "Space", "空格", "Space"],
    HelpKeyWheel => ["Roda", "Wheel", "滚轮", "ホイール"],
    HelpKeyDblClick => ["Duplo clique", "Dbl-click", "双击", "ダブルクリック"],
}

impl Msg {
    /// The text with its `{}` replaced by `value`.
    pub fn fill(self, lang: UiLang, value: impl std::fmt::Display) -> String {
        self.text(lang).replacen("{}", &value.to_string(), 1)
    }
}

/// The name a subtitle look shows: the player's own looks translated, the others as saved.
pub fn look_name(name: &str, lang: UiLang) -> &str {
    match name {
        crate::sub_style::DEFAULT => Msg::LookDefault.text(lang),
        "classic" => Msg::LookClassic.text(lang),
        "black-box" => Msg::LookBlackBox.text(lang),
        "yellow" => Msg::LookYellow.text(lang),
        other => other,
    }
}

/// The languages the player names, by their ISO 639 codes, in each interface language.
const LANGUAGES: &[(&[&str], [&str; 4])] = &[
    (
        &["por", "pt", "pt-br", "pob"],
        ["Português", "Portuguese", "葡萄牙语", "ポルトガル語"],
    ),
    (&["jpn", "ja"], ["Japonês", "Japanese", "日语", "日本語"]),
    (&["eng", "en"], ["Inglês", "English", "英语", "英語"]),
    (
        &["spa", "es"],
        ["Espanhol", "Spanish", "西班牙语", "スペイン語"],
    ),
    (
        &["fre", "fra", "fr"],
        ["Francês", "French", "法语", "フランス語"],
    ),
    (
        &["ger", "deu", "de"],
        ["Alemão", "German", "德语", "ドイツ語"],
    ),
    (
        &["ita", "it"],
        ["Italiano", "Italian", "意大利语", "イタリア語"],
    ),
    (
        &["chi", "zho", "zh"],
        ["Chinês", "Chinese", "中文", "中国語"],
    ),
    (&["kor", "ko"], ["Coreano", "Korean", "韩语", "韓国語"]),
    (&["rus", "ru"], ["Russo", "Russian", "俄语", "ロシア語"]),
    (
        &["ara", "ar"],
        ["Árabe", "Arabic", "阿拉伯语", "アラビア語"],
    ),
    (&["hin", "hi"], ["Hindi", "Hindi", "印地语", "ヒンディー語"]),
    (
        &["pol", "pl"],
        ["Polonês", "Polish", "波兰语", "ポーランド語"],
    ),
    (
        &["dut", "nld", "nl"],
        ["Holandês", "Dutch", "荷兰语", "オランダ語"],
    ),
    (
        &["swe", "sv"],
        ["Sueco", "Swedish", "瑞典语", "スウェーデン語"],
    ),
    (&["tur", "tr"], ["Turco", "Turkish", "土耳其语", "トルコ語"]),
    (
        &["ukr", "uk"],
        ["Ucraniano", "Ukrainian", "乌克兰语", "ウクライナ語"],
    ),
    (&["tha", "th"], ["Tailandês", "Thai", "泰语", "タイ語"]),
    (
        &["vie", "vi"],
        ["Vietnamita", "Vietnamese", "越南语", "ベトナム語"],
    ),
    (
        &["ind", "id"],
        ["Indonésio", "Indonesian", "印度尼西亚语", "インドネシア語"],
    ),
    (
        &["heb", "he"],
        ["Hebraico", "Hebrew", "希伯来语", "ヘブライ語"],
    ),
    (
        &["gre", "ell", "el"],
        ["Grego", "Greek", "希腊语", "ギリシャ語"],
    ),
    (
        &["cze", "ces", "cs"],
        ["Tcheco", "Czech", "捷克语", "チェコ語"],
    ),
    (
        &["hun", "hu"],
        ["Húngaro", "Hungarian", "匈牙利语", "ハンガリー語"],
    ),
    (
        &["fin", "fi"],
        ["Finlandês", "Finnish", "芬兰语", "フィンランド語"],
    ),
    (
        &["nor", "nob", "nno", "nb", "nn", "no"],
        ["Norueguês", "Norwegian", "挪威语", "ノルウェー語"],
    ),
    (
        &["dan", "da"],
        ["Dinamarquês", "Danish", "丹麦语", "デンマーク語"],
    ),
    (
        &["cat", "ca"],
        ["Catalão", "Catalan", "加泰罗尼亚语", "カタルーニャ語"],
    ),
    (&["lat", "la"], ["Latim", "Latin", "拉丁语", "ラテン語"]),
    (
        &["baq", "eus", "eu"],
        ["Basco", "Basque", "巴斯克语", "バスク語"],
    ),
    (
        &["fil", "tgl", "tl"],
        ["Filipino", "Filipino", "菲律宾语", "フィリピン語"],
    ),
    (
        &["glg", "gl"],
        ["Galego", "Galician", "加利西亚语", "ガリシア語"],
    ),
    (
        &["hrv", "hr"],
        ["Croata", "Croatian", "克罗地亚语", "クロアチア語"],
    ),
    (
        &["may", "msa", "ms"],
        ["Malaio", "Malay", "马来语", "マレー語"],
    ),
    (
        &["rum", "ron", "ro"],
        ["Romeno", "Romanian", "罗马尼亚语", "ルーマニア語"],
    ),
    (
        &["slo", "slk", "sk"],
        ["Eslovaco", "Slovak", "斯洛伐克语", "スロバキア語"],
    ),
    (
        &["slv", "sl"],
        ["Esloveno", "Slovenian", "斯洛文尼亚语", "スロベニア語"],
    ),
    (
        &["bul", "bg"],
        ["Búlgaro", "Bulgarian", "保加利亚语", "ブルガリア語"],
    ),
    (
        &["srp", "sr"],
        ["Sérvio", "Serbian", "塞尔维亚语", "セルビア語"],
    ),
    (
        &["per", "fas", "fa"],
        ["Persa", "Persian", "波斯语", "ペルシア語"],
    ),
    (
        &["ice", "isl", "is"],
        ["Islandês", "Icelandic", "冰岛语", "アイスランド語"],
    ),
    (
        &["est", "et"],
        ["Estoniano", "Estonian", "爱沙尼亚语", "エストニア語"],
    ),
    (
        &["lav", "lv"],
        ["Letão", "Latvian", "拉脱维亚语", "ラトビア語"],
    ),
    (
        &["lit", "lt"],
        ["Lituano", "Lithuanian", "立陶宛语", "リトアニア語"],
    ),
    (
        &["ben", "bn"],
        ["Bengali", "Bengali", "孟加拉语", "ベンガル語"],
    ),
    (&["tam", "ta"], ["Tâmil", "Tamil", "泰米尔语", "タミル語"]),
    (&["tel", "te"], ["Telugo", "Telugu", "泰卢固语", "テルグ語"]),
    (
        &["mal", "ml"],
        ["Malaiala", "Malayalam", "马拉雅拉姆语", "マラヤーラム語"],
    ),
    (
        &["kan", "kn"],
        ["Canarês", "Kannada", "卡纳达语", "カンナダ語"],
    ),
];

/// The codes of the language `code` names (its own entry of [`LANGUAGES`]) and its names in
/// the four interface languages; `None` for a code the table lacks.
pub fn language_entry(code: &str) -> Option<(&'static [&'static str], [&'static str; 4])> {
    let code = code.trim().to_ascii_lowercase();
    let base = code.split(['-', '_']).next().unwrap_or("");
    LANGUAGES
        .iter()
        .find(|(codes, _)| codes.contains(&code.as_str()))
        .or_else(|| LANGUAGES.iter().find(|(codes, _)| codes.contains(&base)))
        .map(|&(codes, names)| (codes, names))
}

/// Every name the table gives a language, lowercased and cached once for O(1) lookup.
pub fn language_words() -> &'static std::collections::HashSet<String> {
    static WORDS: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        LANGUAGES
            .iter()
            .flat_map(|(_, names)| names.iter().map(|n| n.to_lowercase()))
            .collect()
    })
}

/// The first code of the language whose name, in any interface language, is `word` (lowercase).
pub fn language_named(word: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(_, names)| names.iter().any(|n| n.to_lowercase() == word))
        .map(|(codes, _)| codes[0])
}

/// The name of an ISO 639 language code in `lang`; `None` for "undetermined" and the like,
/// and an unknown code as written.
pub fn language_name(code: &str, lang: UiLang) -> Option<String> {
    let code = code.trim().to_ascii_lowercase();
    if matches!(code.as_str(), "" | "und" | "zxx" | "mul") {
        return None;
    }
    Some(language_entry(&code).map_or(code.clone(), |(_, names)| names[lang as usize].to_owned()))
}

/// Maps a typed update error to a short localized message.
pub fn update_error_msg(kind: crate::update::UpdateErrorKind) -> Msg {
    use crate::update::UpdateErrorKind::*;
    match kind {
        Network => Msg::UpdateErrNetwork,
        Signature => Msg::UpdateErrSignature,
        Checksum => Msg::UpdateErrChecksum,
        HttpStatus => Msg::UpdateErrServer,
        Unsupported => Msg::UpdateErrUnsupported,
        Disk => Msg::UpdateErrDisk,
        Cancelled | Unknown => Msg::UpdateFailedShort,
    }
}

/// The desktop locale string: POSIX env vars first, then Windows user locale APIs.
pub fn system_locale() -> Option<String> {
    if let Some(value) = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
    {
        return Some(value);
    }
    #[cfg(windows)]
    {
        windows_user_locale()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Maps a Windows primary LANGID (`langid & 0x03FF`) to its ISO 639-1 code.
#[cfg(any(windows, test))]
fn langid_to_code(langid: u16) -> Option<&'static str> {
    match langid & 0x03FF {
        0x01 => Some("ar"),
        0x04 => Some("zh"),
        0x05 => Some("cs"),
        0x06 => Some("da"),
        0x07 => Some("de"),
        0x08 => Some("el"),
        0x09 => Some("en"),
        0x0A => Some("es"),
        0x0B => Some("fi"),
        0x0C => Some("fr"),
        0x0D => Some("he"),
        0x0E => Some("hu"),
        0x10 => Some("it"),
        0x11 => Some("ja"),
        0x12 => Some("ko"),
        0x13 => Some("nl"),
        0x14 => Some("no"),
        0x15 => Some("pl"),
        0x16 => Some("pt"),
        0x18 => Some("ro"),
        0x19 => Some("ru"),
        0x1D => Some("sv"),
        0x1E => Some("th"),
        0x1F => Some("tr"),
        0x21 => Some("id"),
        0x22 => Some("uk"),
        0x2A => Some("vi"),
        0x39 => Some("hi"),
        _ => None,
    }
}

#[cfg(windows)]
fn windows_user_locale() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
        fn GetUserDefaultUILanguage() -> u16;
    }
    let mut buf = [0u16; 85];
    // SAFETY: `buf` is a writable UTF-16 buffer of `buf.len()` code units.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len > 1 {
        let slice = &buf[..(len as usize - 1).min(buf.len())];
        let name = String::from_utf16_lossy(slice);
        if !name.is_empty() {
            return Some(name);
        }
    }
    // SAFETY: `GetUserDefaultUILanguage` takes no pointers and has no preconditions.
    let langid = unsafe { GetUserDefaultUILanguage() };
    langid_to_code(langid).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_map_to_the_four_languages_and_anything_else_to_english() {
        assert_eq!(UiLang::from_locale("pt_BR.UTF-8"), UiLang::Pt);
        assert_eq!(UiLang::from_locale("PT-BR"), UiLang::Pt);
        assert_eq!(UiLang::from_locale("ja_JP.UTF-8"), UiLang::Ja);
        assert_eq!(UiLang::from_locale("zh_CN.UTF-8"), UiLang::Zh);
        assert_eq!(UiLang::from_locale("zh-TW"), UiLang::Zh);
        assert_eq!(UiLang::from_locale("en_US"), UiLang::En);
        assert_eq!(UiLang::from_locale("de_DE.UTF-8"), UiLang::En);
        assert_eq!(UiLang::from_locale("C"), UiLang::En);
        assert_eq!(UiLang::parse("ja"), Some(UiLang::Ja));
        assert_eq!(UiLang::parse("jp"), None);
        assert_eq!(langid_to_code(0x0416), Some("pt"));
        assert_eq!(langid_to_code(0x0804), Some("zh"));
        assert_eq!(langid_to_code(0x0411), Some("ja"));
        assert_eq!(langid_to_code(0x0409), Some("en"));
        assert_eq!(Msg::Track.fill(UiLang::Zh, 2), "轨道 2");
        assert!(UiLang::Zh.cjk_families().contains(&"Microsoft YaHei UI"));
        assert!(UiLang::Ja.cjk_families().contains(&"Yu Gothic UI"));
    }

    #[test]
    fn every_text_has_four_translations_and_values_fill_their_place() {
        let langs = [UiLang::Pt, UiLang::En, UiLang::Zh, UiLang::Ja];
        for msg in Msg::ALL {
            for lang in langs {
                assert!(!msg.text(lang).trim().is_empty(), "{msg:?} {lang:?}");
            }
            let holes: Vec<usize> = langs
                .iter()
                .map(|l| msg.text(*l).matches("{}").count())
                .collect();
            assert!(
                holes.iter().all(|h| *h == holes[0] && *h <= 1),
                "{msg:?} {holes:?}"
            );
        }
        assert_eq!(Msg::EpisodeOf.fill(UiLang::Zh, 24), "集 · 共 24 集");
        assert_eq!(Msg::EpisodeOf.fill(UiLang::Pt, 24), "de 24");
        for (_, names) in LANGUAGES {
            assert!(names.iter().all(|n| !n.is_empty()));
        }
    }

    #[test]
    fn language_names_follow_the_interface_and_numbers_its_marks() {
        assert_eq!(
            language_name("pob", UiLang::Pt).as_deref(),
            Some("Português")
        );
        assert_eq!(
            language_name("POR", UiLang::En).as_deref(),
            Some("Portuguese")
        );
        assert_eq!(language_name("jpn", UiLang::Ja).as_deref(), Some("日本語"));
        assert_eq!(language_name("jpn", UiLang::Zh).as_deref(), Some("日语"));
        assert_eq!(language_name("und", UiLang::En), None);
        assert_eq!(language_name("tlh", UiLang::En).as_deref(), Some("tlh"));
        assert_eq!(UiLang::Pt.decimal(23.976, 3), "23,976");
        assert_eq!(UiLang::En.decimal(23.976, 3), "23.976");
        assert_eq!(UiLang::Ja.decimal(24.0, 3), "24");
        assert_eq!(UiLang::Pt.grouped(1_204), "1.204");
        assert_eq!(UiLang::En.grouped(1_000_000), "1,000,000");
        assert_eq!(UiLang::En.grouped(12), "12");
    }

    #[test]
    fn update_error_kinds_localize_in_all_four_languages() {
        use crate::update::UpdateErrorKind::*;
        let kinds = [
            Network,
            Signature,
            Checksum,
            HttpStatus,
            Unsupported,
            Disk,
            Cancelled,
            Unknown,
        ];
        for kind in kinds {
            let msg = update_error_msg(kind);
            let en = msg.text(UiLang::En);
            assert!(!en.is_empty());
            for lang in [UiLang::Pt, UiLang::Zh, UiLang::Ja] {
                let text = msg.text(lang);
                assert!(!text.is_empty());
                assert_ne!(
                    text, en,
                    "update error {kind:?} in {lang:?} must be localized, not English"
                );
            }
        }
    }
}
