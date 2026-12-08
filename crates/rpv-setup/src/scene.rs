//! The installer's window as the approved mock draws it (`.preview/instalador/mock.html`): every
//! frame is a function of the state, the time since it began, the progress and the language.
//! Coordinates are the mock's 720 x 506 CSS px; the painter scales them.

use crate::paint::{Glyph, Op, Rgb, Seg, Shape, WHITE};
use crate::text::{Fonts, Run, Style};
use std::f32::consts::{PI, TAU};

const CX: f32 = 360.0;
const CY: f32 = 486.0;
const R: f32 = 272.0;
const PILL: Rgb = [6.0 / 255.0, 7.0 / 255.0, 9.0 / 255.0];
const MENU: Rgb = [12.0 / 255.0, 13.0 / 255.0, 15.0 / 255.0];
const INK: Rgb = [28.0 / 255.0, 26.0 / 255.0, 23.0 / 255.0];
const AMBER: Rgb = [236.0 / 255.0, 184.0 / 255.0, 110.0 / 255.0];
const BLACK: Rgb = [0.0; 3];
static OG1: [(f32, f32); 6] = [
    (0.0, 0.0),
    (0.1, 0.34),
    (0.29, 0.0),
    (0.73, 0.0),
    (0.88, 0.38),
    (1.0, 0.2),
];
static OG2: [(f32, f32); 4] = [(0.0, 0.36), (0.3, 0.12), (0.7, 0.14), (1.0, 0.36)];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Welcome,
    Installing,
    Done,
    Error,
    Closing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Pt,
    En,
    Zh,
    Ja,
}

/// Internal wrapper exit codes (100..=104), kept separate from Inno Setup's own codes (1..=8).
pub const EXIT_EMPTY_PAYLOAD: u32 = 100;
pub const EXIT_TEMP_DIR: u32 = 101;
pub const EXIT_EXTRACT: u32 = 102;
pub const EXIT_LAUNCH: u32 = 103;
pub const EXIT_INTERRUPTED: u32 = 104;

struct Words {
    name: &'static str,
    welcome: [&'static str; 2],
    installing: [&'static str; 2],
    done: [&'static str; 2],
    confirm: &'static str,
    error: [&'static str; 2],
    err_empty_payload: &'static str,
    err_temp_dir: &'static str,
    err_extract: &'static str,
    err_launch: &'static str,
    err_interrupted: &'static str,
    install: &'static str,
    open: &'static str,
    retry: &'static str,
    def: &'static str,
}

static PT: Words = Words {
    name: "Português",
    welcome: ["", "Vídeos com a imagem restaurada."],
    installing: ["Instalando", ""],
    done: ["Pronto", ""],
    confirm: "Confirme o rpv como padrão no Windows.",
    error: ["Não deu para instalar", "Feche o rpv e tente de novo."],
    err_empty_payload: "Instalador incompleto. Baixe de novo.",
    err_temp_dir: "Sem permissão na pasta temporária.",
    err_extract: "Não deu para extrair. Verifique o espaço em disco.",
    err_launch: "Não deu para iniciar o instalador. Veja rpv-setup.log.",
    err_interrupted: "A instalação foi interrompida. Tente de novo.",
    install: "Instalar",
    open: "Abrir o rpv",
    retry: "Tentar de novo",
    def: "Player padrão",
};
static EN: Words = Words {
    name: "English",
    welcome: ["", "Videos with the picture restored."],
    installing: ["Installing", ""],
    done: ["Done", ""],
    confirm: "Confirm rpv as the default in Windows.",
    error: ["Couldn’t install", "Close rpv and try again."],
    err_empty_payload: "Installer is incomplete. Download it again.",
    err_temp_dir: "Could not create a temporary folder.",
    err_extract: "Could not unpack files. Check free disk space.",
    err_launch: "Could not start the installer. See rpv-setup.log.",
    err_interrupted: "Installation was interrupted. Try again.",
    install: "Install",
    open: "Open rpv",
    retry: "Try again",
    def: "Default player",
};
static ZH: Words = Words {
    name: "简体中文",
    welcome: ["", "画面经过修复的视频。"],
    installing: ["正在安装", ""],
    done: ["完成", ""],
    confirm: "请在 Windows 中将 rpv 设为默认。",
    error: ["无法安装", "请关闭 rpv 后重试。"],
    err_empty_payload: "安装程序不完整，请重新下载。",
    err_temp_dir: "无法创建临时文件夹。",
    err_extract: "无法解压文件，请检查磁盘空间。",
    err_launch: "无法启动安装程序，请查看 rpv-setup.log。",
    err_interrupted: "安装已中断，请重试。",
    install: "安装",
    open: "打开 rpv",
    retry: "重试",
    def: "默认播放器",
};
static JA: Words = Words {
    name: "日本語",
    welcome: ["", "画面を修復した動画。"],
    installing: ["インストール中", ""],
    done: ["完了", ""],
    confirm: "Windows で rpv を既定に設定してください。",
    error: [
        "インストールできませんでした",
        "rpv を閉じて、もう一度お試しください。",
    ],
    err_empty_payload: "インストーラーが不完全です。もう一度ダウンロードしてください。",
    err_temp_dir: "一時フォルダーを作成できませんでした。",
    err_extract: "ファイルを展開できませんでした。空き容量を確認してください。",
    err_launch: "インストーラーを起動できませんでした。rpv-setup.log を確認してください。",
    err_interrupted: "インストールが中断されました。もう一度お試しください。",
    install: "インストール",
    open: "rpv を開く",
    retry: "もう一度",
    def: "既定のプレーヤー",
};

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::Pt, Lang::En, Lang::Zh, Lang::Ja];
    /// The code the player's `ui-lang` and the Inno setup's `/LANG=` take.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Pt => "pt",
            Lang::En => "en",
            Lang::Zh => "zh",
            Lang::Ja => "ja",
        }
    }
    pub fn from_code(code: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.code() == code)
    }
    fn words(self) -> &'static Words {
        match self {
            Lang::Pt => &PT,
            Lang::En => &EN,
            Lang::Zh => &ZH,
            Lang::Ja => &JA,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Go,
    Open,
    Close,
    LangChip,
    DefChip,
    Item(Lang),
}

/// What the window asks of the program after a click or a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Install,
    OpenPlayer,
    Hide,
}

pub struct Frame {
    pub ops: Vec<Op>,
    pub opacity: f32,
    /// Clickable areas, CSS px, the topmost last.
    pub hits: Vec<([f32; 4], Hit)>,
}

impl Frame {
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3])
            .map(|h| h.1)
    }
}

pub struct Scene {
    pub state: State,
    pub since: f64,
    prev_state: Option<State>,
    prev_text: Option<[&'static str; 2]>,
    pub lang: Lang,
    lang_t: f64,
    pub as_default: bool,
    pub menu_open: bool,
    /// Shown progress, eased toward `target` (the setup's own count).
    pub progress: f32,
    pub target: f32,
    /// The setup's exit code once it ended.
    pub exit: Option<u32>,
    pub hover: Option<Hit>,
    spin: f32,
    speed: f32,
    last: Option<f64>,
}

fn ease(t: f32) -> f32 {
    if t <= 0.0 {
        0.0
    } else if t >= 1.0 {
        1.0
    } else {
        t * t * (3.0 - 2.0 * t)
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn round(a: [f32; 2], b: [f32; 2], hw: f32) -> Seg {
    Seg {
        a,
        b,
        hw,
        butt: false,
    }
}

fn polyline(points: &[[f32; 2]], hw: f32, out: &mut Vec<Seg>) {
    out.extend(points.windows(2).map(|p| round(p[0], p[1], hw)));
}

fn quad(out: &mut Vec<[f32; 2]>, c: [f32; 2], p: [f32; 2]) {
    let s = *out.last().expect("a start point");
    for i in 1..=8 {
        let t = i as f32 / 8.0;
        let u = 1.0 - t;
        out.push([
            u * u * s[0] + 2.0 * u * t * c[0] + t * t * p[0],
            u * u * s[1] + 2.0 * u * t * c[1] + t * t * p[1],
        ]);
    }
}

fn arc(c: [f32; 2], r: f32, a0: f32, a1: f32) -> Vec<[f32; 2]> {
    let n = (((a1 - a0).abs() * r) / 3.0).ceil().max(1.0) as usize;
    (0..=n)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / n as f32;
            [c[0] + r * a.cos(), c[1] + r * a.sin()]
        })
        .collect()
}

/// An SVG arc command with equal radii and no rotation, as center, start angle and sweep.
fn svg_arc(p1: [f32; 2], p2: [f32; 2], r: f32, large: bool, sweep: bool) -> ([f32; 2], f32, f32) {
    let (hx, hy) = ((p1[0] - p2[0]) / 2.0, (p1[1] - p2[1]) / 2.0);
    let d2 = hx * hx + hy * hy;
    let mut k = ((r * r - d2) / d2).max(0.0).sqrt();
    if large == sweep {
        k = -k;
    }
    let (cx, cy) = (k * hy, -k * hx);
    let c = [cx + (p1[0] + p2[0]) / 2.0, cy + (p1[1] + p2[1]) / 2.0];
    let a1 = (hy - cy).atan2(hx - cx);
    let a2 = (-hy - cy).atan2(-hx - cx);
    let mut delta = a2 - a1;
    if sweep && delta < 0.0 {
        delta += TAU;
    } else if !sweep && delta > 0.0 {
        delta -= TAU;
    }
    (c, a1, delta)
}

impl Scene {
    pub fn new(lang: Lang, now: f64) -> Self {
        Self {
            state: State::Welcome,
            since: now,
            prev_state: None,
            prev_text: None,
            lang,
            lang_t: -9.0,
            as_default: true,
            menu_open: false,
            progress: 0.0,
            target: 0.0,
            exit: None,
            hover: None,
            spin: 0.0,
            speed: TAU / 120.0,
            last: None,
        }
    }

    /// Localized error subtitle for `exit` (distinguishing internal wrapper codes 100..=104
    /// from Inno Setup's own exit codes 1..=8).
    pub fn error_subtitle(lang: Lang, exit: Option<u32>) -> &'static str {
        let w = lang.words();
        match exit {
            Some(EXIT_EMPTY_PAYLOAD) => w.err_empty_payload,
            Some(EXIT_TEMP_DIR) => w.err_temp_dir,
            Some(EXIT_EXTRACT) => w.err_extract,
            Some(EXIT_LAUNCH) => w.err_launch,
            Some(EXIT_INTERRUPTED) => w.err_interrupted,
            _ => w.error[1],
        }
    }

    fn words(&self, s: State) -> [&'static str; 2] {
        let w = self.lang.words();
        match s {
            State::Welcome => w.welcome,
            State::Installing => w.installing,
            State::Done | State::Closing => {
                [w.done[0], if self.as_default { w.confirm } else { "" }]
            }
            State::Error => [w.error[0], Self::error_subtitle(self.lang, self.exit)],
        }
    }

    fn go(&mut self, s: State, now: f64) {
        self.prev_state = Some(self.state);
        self.prev_text = Some(self.words(self.state));
        self.state = s;
        self.since = now;
        if s == State::Installing {
            (self.progress, self.target, self.exit) = (0.0, 0.0, None);
        }
    }

    /// The install failed after the window was closed: back, showing the error.
    pub fn reopen_failed(&mut self, now: f64) {
        (self.prev_state, self.prev_text) = (None, None);
        self.state = State::Error;
        self.since = now;
    }

    pub fn set_lang(&mut self, lang: Lang, now: f64) {
        self.lang = lang;
        self.lang_t = now;
    }

    /// A click on `hit` (or outside every area).
    pub fn press(&mut self, hit: Option<Hit>, now: f64) -> Option<Action> {
        match hit {
            Some(Hit::LangChip) if self.state == State::Welcome => {
                self.menu_open = !self.menu_open;
                return None;
            }
            Some(Hit::Item(lang)) => self.set_lang(lang, now),
            _ => {}
        }
        self.menu_open = false;
        match (hit?, self.state) {
            (Hit::Go, State::Welcome) => {
                self.go(State::Installing, now);
                Some(Action::Install)
            }
            (Hit::DefChip, State::Welcome) => {
                self.as_default = !self.as_default;
                None
            }
            (Hit::Open, State::Done) => {
                self.go(State::Closing, now);
                Some(Action::OpenPlayer)
            }
            (Hit::Open, State::Error) => {
                self.go(State::Installing, now);
                Some(Action::Install)
            }
            (Hit::Close, s) if s != State::Closing => {
                self.go(State::Closing, now);
                Some(Action::Hide)
            }
            _ => None,
        }
    }

    /// Enter does what the pill on screen says.
    pub fn enter(&mut self, now: f64) -> Option<Action> {
        let ready = now - self.since > 0.75;
        match self.state {
            State::Welcome => self.press(Some(Hit::Go), now),
            State::Done | State::Error if ready => self.press(Some(Hit::Open), now),
            _ => None,
        }
    }

    pub fn frame(&mut self, now: f64, fonts: &mut Fonts, s: f32) -> Frame {
        fonts.begin_frame();
        let dt = self.last.map_or(0.0, |l| (now - l).clamp(0.0, 0.05) as f32);
        self.last = Some(now);
        if self.state == State::Installing {
            if self.exit == Some(0) {
                self.target = 1.0;
            }
            self.progress += (self.target - self.progress) * (1.0 - (-dt * 6.0).exp());
            let t = (now - self.since) as f32;
            match self.exit {
                Some(0) if self.progress > 0.995 && t > 1.0 => self.go(State::Done, now),
                Some(c) if c != 0 && t > 1.0 => self.go(State::Error, now),
                _ => {}
            }
        }
        // The disc drifts at rest, turns faster while installing.
        let goal = if self.state == State::Installing {
            TAU / 36.0
        } else {
            TAU / 120.0
        };
        self.speed += (goal - self.speed) * (1.0 - (-dt * 2.2).exp());
        self.spin = (self.spin + self.speed * dt) % TAU;

        let real_t = (now - self.since) as f32;
        let live = self.state != State::Closing;
        // Closing shows the state it left, settled, while the whole window fades.
        let (state, t, prev_state, prev_text) = if live {
            (self.state, real_t, self.prev_state, self.prev_text)
        } else {
            (self.prev_state.unwrap_or(State::Done), 99.0, None, None)
        };
        let opacity = match (self.state, self.prev_state) {
            (State::Closing, _) => 1.0 - ease(real_t / 0.5),
            (State::Welcome, None) => ease(real_t / 0.4),
            _ => 1.0,
        };
        let w = self.lang.words();
        let sc = self.lang == Lang::Zh;
        let lk = ease(((now - self.lang_t) / 0.28) as f32);
        let mut d = Draw {
            fonts,
            s,
            ops: Vec::new(),
            hits: Vec::new(),
        };

        d.op(
            Shape::Ring {
                x: 0.0,
                y: 0.0,
                w: 720.0,
                h: 506.0,
                r: 14.0,
                width: 1.0,
            },
            WHITE,
            0.09,
        );

        // Orbits: slow precession; they stay when the disc leaves.
        let n = now as f32;
        d.op(
            Shape::Ellipse {
                cx: 360.0,
                cy: 300.0,
                rx: 490.0,
                ry: 186.0,
                angle: (-3.0 + 2.2 * (n * 0.19).sin()).to_radians(),
                hw: 0.65,
                stops: &OG1,
            },
            WHITE,
            1.0,
        );
        d.op(
            Shape::Ellipse {
                cx: 362.0,
                cy: 330.0,
                rx: 306.0,
                ry: 70.0 + 8.0 * (n * 0.31).sin(),
                angle: (5.0 + 3.0 * (n * 0.23 + 1.0).sin()).to_radians(),
                hw: 0.65,
                stops: &OG2,
            },
            WHITE,
            1.0,
        );

        // The disc sinks when done; its compressed twin fades as the install runs.
        let after = matches!(state, State::Done | State::Error);
        let sink = if after { ease(t / 0.8) } else { 0.0 };
        let disc_y = CY - R + sink * (R + 40.0);
        let raw = match state {
            State::Welcome => 1.0,
            State::Installing => 1.0 - self.progress,
            _ => 0.0,
        };
        d.op(
            Shape::Disc {
                cx: CX - R + 273.0,
                cy: disc_y + 273.0,
                spin: self.spin,
                clean: 1.0 - sink * 0.6,
                raw: raw * (1.0 - sink * 0.6),
            },
            WHITE,
            1.0,
        );

        // Progress along the disc's rim.
        let arc_on = if state == State::Installing {
            ease(t / 0.5)
        } else {
            0.0
        };
        if arc_on > 0.0 {
            let (rr, a0, a1) = (R - 13.0, PI + 0.06, TAU - 0.06);
            let ah = lerp(a0, a1, self.progress);
            let mut track = Vec::new();
            polyline(&arc([CX, CY], rr, a0, a1), 1.25, &mut track);
            d.op(Shape::Strokes(track), WHITE, 0.30 * arc_on);
            let mut fill = Vec::new();
            polyline(&arc([CX, CY], rr, a0, ah.max(a0 + 0.001)), 1.25, &mut fill);
            d.op(Shape::Strokes(fill), WHITE, arc_on);
            let head = [CX + rr * ah.cos(), CY + rr * ah.sin()];
            d.op(Shape::Strokes(vec![round(head, head, 5.5)]), WHITE, arc_on);
        }

        // Logo: big and centered on welcome; it settles in the corner, as on the player's home.
        let corner = match (state, prev_state) {
            (State::Welcome, _) => 0.0,
            (_, Some(State::Welcome)) => ease(t / 0.5),
            _ => 1.0,
        };
        let bs = lerp(1.0, 1.0 / 3.3, corner);
        let brand = Style {
            weight: 380.0,
            opsz: Some(72.0),
            ..Style::new(72.0)
        };
        let full = d.run("rpv", brand);
        let bw = 86.0 + 23.0 + full.width;
        let (bx, by) = (lerp(CX - bw / 2.0, 20.0, corner), lerp(50.0, 16.0, corner));
        let o = lerp(1.0, 0.84, corner);
        let k = 86.0 / 370.0 * bs;
        let map = |p: [f32; 2]| {
            [
                bx + (p[0] - 70.0) * k,
                by + ((p[1] - 130.0) * 86.0 / 370.0 + 15.11) * bs,
            ]
        };
        logo(&mut d, map, k, false, WHITE, o);
        let small = d.run(
            "rpv",
            Style {
                size: 72.0 * bs,
                ..brand
            },
        );
        d.text(
            &small,
            bx + 109.0 * bs,
            by + full.baseline_in(0.0, 86.0) * bs,
            WHITE,
            o,
        );

        // Close.
        d.rrect(674.0, 16.0, 30.0, 30.0, 7.0, WHITE, 0.14);
        let x = vec![
            Seg {
                a: [685.0, 27.0],
                b: [693.0, 35.0],
                hw: 0.65,
                butt: true,
            },
            Seg {
                a: [693.0, 27.0],
                b: [685.0, 35.0],
                hw: 0.65,
                butt: true,
            },
        ];
        d.op(Shape::Strokes(x), WHITE, 0.84);
        if live {
            d.hits.push(([674.0, 16.0, 30.0, 30.0], Hit::Close));
        }

        // Titles cross-fade with a short rise; done and error sit lower.
        let [title, sub] = self.words(state);
        let ty = if after { 180.0 } else { 76.0 };
        let wait = if prev_state == Some(State::Welcome) {
            0.42
        } else {
            0.2
        };
        let (out, kk) = if prev_text.is_some() {
            (ease(t / 0.22), ease((t - wait) / 0.38))
        } else {
            (1.0, 1.0)
        };
        let title_style = Style {
            weight: 380.0,
            opsz: Some(72.0),
            tracking: -0.25,
            ..Style::new(50.0)
        }
        .sc(sc);
        let top = ty + (1.0 - kk) * 10.0;
        // A long title (the Japanese error) would touch the edges: it shrinks to fit.
        let fit = |d: &mut Draw, text: &str| {
            let run = d.run(text, title_style);
            if run.width <= 640.0 {
                run
            } else {
                d.run(
                    text,
                    Style {
                        size: 50.0 * 640.0 / run.width,
                        ..title_style
                    },
                )
            }
        };
        let t1 = fit(&mut d, title);
        d.text(
            &t1,
            (720.0 - t1.width) / 2.0,
            t1.baseline_in(top, 50.0),
            WHITE,
            kk,
        );
        if let Some(prev) = prev_text {
            let from = if matches!(prev_state, Some(State::Welcome | State::Installing)) {
                76.0
            } else {
                180.0
            };
            let t2 = fit(&mut d, prev[0]);
            d.text(
                &t2,
                (720.0 - t2.width) / 2.0,
                t2.baseline_in(from - out * 8.0, 50.0),
                WHITE,
                1.0 - out,
            );
        }
        let (line, line_alpha) = match prev_text {
            Some(prev) if sub.is_empty() && !prev[1].is_empty() => (prev[1], 1.0 - out),
            _ => (sub, if sub.is_empty() { 0.0 } else { kk * lk }),
        };
        let why = state == State::Error;
        let sub_top =
            if state == State::Welcome || (prev_state == Some(State::Welcome) && sub.is_empty()) {
                160.0
            } else {
                ty + 66.0
            };
        let sub_run = d.run(
            line,
            Style {
                italic: why,
                ..Style::new(18.0).sc(sc)
            },
        );
        let (sub_color, sub_alpha) = if why { (AMBER, 0.95) } else { (WHITE, 0.72) };
        d.text(
            &sub_run,
            (720.0 - sub_run.width) / 2.0,
            sub_run.baseline_normal(sub_top),
            sub_color,
            sub_alpha * line_alpha,
        );

        // "Install" on the disc, with its key.
        let go_on = match state {
            State::Welcome if prev_text.is_some() => ease(t / 0.4),
            State::Welcome => 1.0,
            State::Installing => 1.0 - ease(t / 0.25),
            _ => 0.0,
        };
        let key = d.run("Enter", Style::new(14.0));
        let kw = (key.width + 16.0).max(26.0);
        if go_on > 0.0 {
            let label = d.run(w.install, Style::new(19.0).sc(sc));
            let gw = 8.0 + 40.0 + 18.0 + label.width + 18.0 + 2.0 + kw + 10.0;
            let (gx, gy) = (CX - gw / 2.0, 349.0 + (1.0 - go_on) * 6.0);
            let hover = self.hover == Some(Hit::Go);
            d.rrect(
                gx,
                gy,
                gw,
                56.0,
                28.0,
                PILL,
                if hover { 0.92 } else { 0.80 } * go_on,
            );
            d.op(
                Shape::Strokes(vec![round(
                    [gx + 28.0, gy + 28.0],
                    [gx + 28.0, gy + 28.0],
                    20.0,
                )]),
                WHITE,
                go_on,
            );
            let k = 17.0 / 12.0;
            let (ix, iy) = (gx + 28.0 - 8.5, gy + 28.0 - 8.5);
            let play: Vec<[f32; 2]> = [[3.6, 2.2], [9.6, 6.0], [3.6, 9.8], [3.6, 2.2]]
                .iter()
                .map(|p| [ix + p[0] * k, iy + p[1] * k])
                .collect();
            let mut segs = Vec::new();
            polyline(&play, 0.65 * k, &mut segs);
            d.op(Shape::Strokes(segs), INK, go_on);
            pill_text(&mut d, &label, &key, kw, gx, gy, lk * go_on, go_on);
            if live && state == State::Welcome {
                d.hits.push(([gx, gy, gw, 56.0], Hit::Go));
            }

            // Language and default player: welcome only; they leave with the pill.
            let chip = Style::new(16.0).sc(sc);
            let name = d.run(w.name, chip);
            let def = d.run(w.def, chip);
            let w1 = 14.0 + name.width + 9.0 + 9.0 + 14.0;
            let w2 = 14.0 + 10.0 + 9.0 + def.width + 14.0;
            let opx = CX - (w1 + 10.0 + w2) / 2.0;
            let oy = 432.0 + (1.0 - go_on) * 6.0;
            let x2 = opx + w1 + 10.0;
            for (cx, cw, hit) in [(opx, w1, Hit::LangChip), (x2, w2, Hit::DefChip)] {
                let hover = self.hover == Some(hit);
                d.rrect(
                    cx,
                    oy,
                    cw,
                    34.0,
                    17.0,
                    PILL,
                    if hover { 0.92 } else { 0.80 } * go_on,
                );
                let run = if hit == Hit::LangChip { &name } else { &def };
                let at = if hit == Hit::LangChip {
                    cx + 14.0
                } else {
                    cx + 33.0
                };
                d.text(
                    run,
                    at,
                    run.baseline_in(oy, 34.0),
                    WHITE,
                    if hover { 1.0 } else { 0.84 } * lk * go_on,
                );
                if live && state == State::Welcome {
                    d.hits.push(([cx, oy, cw, 34.0], hit));
                }
            }
            let (vx, vy) = (opx + 14.0 + name.width + 9.0, oy + 12.5);
            let chevron: Vec<[f32; 2]> = [[1.5, 3.5], [5.0, 7.0], [8.5, 3.5]]
                .iter()
                .map(|p| [vx + p[0] * 0.9, vy + p[1] * 0.9])
                .collect();
            let mut segs = Vec::new();
            polyline(&chevron, 0.63, &mut segs);
            d.op(Shape::Strokes(segs), WHITE, 0.84 * go_on);
            mark(&mut d, x2 + 14.0, oy + 12.0, self.as_default, go_on);
        }

        // The language menu, over the pills.
        if self.menu_open && state == State::Welcome && live {
            let opx = d
                .hits
                .iter()
                .find(|h| h.1 == Hit::LangChip)
                .map_or(CX, |h| h.0[0]);
            let (mx, my) = (opx, 432.0 - 8.0 - 156.0);
            d.rrect(mx, my, 176.0, 156.0, 12.0, MENU, 1.0);
            d.op(
                Shape::Ring {
                    x: mx,
                    y: my,
                    w: 176.0,
                    h: 156.0,
                    r: 12.0,
                    width: 1.0,
                },
                WHITE,
                0.12,
            );
            for (i, lang) in Lang::ALL.into_iter().enumerate() {
                let (ix, iy) = (mx + 6.0, my + 6.0 + i as f32 * 36.0);
                let hover = self.hover == Some(Hit::Item(lang));
                if hover {
                    d.rrect(ix, iy, 164.0, 36.0, 8.0, WHITE, 0.08);
                }
                let cur = lang == self.lang;
                let run = d.run(
                    lang.words().name,
                    Style::new(17.0).sc(sc || lang == Lang::Zh),
                );
                // The mock's flex row centres the line box, which sits 1 px above `baseline_in` here.
                d.text(
                    &run,
                    ix + 34.0,
                    run.baseline_in(iy, 36.0) - 1.0,
                    WHITE,
                    if cur || hover { 1.0 } else { 0.72 },
                );
                if cur {
                    mark(&mut d, ix + 12.0, iy + 13.0, true, 1.0);
                }
                d.hits.push(([ix, iy, 164.0, 36.0], Hit::Item(lang)));
            }
        }

        // "Open rpv" (or "Try again") under the title when done.
        let open_on = if after { ease((t - 0.35) / 0.4) } else { 0.0 };
        if open_on > 0.0 {
            let label = d.run(
                if state == State::Error {
                    w.retry
                } else {
                    w.open
                },
                Style::new(19.0).sc(sc),
            );
            let ow = 8.0 + 40.0 + 18.0 + label.width + 18.0 + 2.0 + kw + 10.0;
            let (ox, oy) = (
                CX - ow / 2.0,
                if sub.is_empty() { 262.0 } else { 296.0 } + (1.0 - open_on) * 8.0,
            );
            let hover = self.hover == Some(Hit::Open);
            d.rrect(
                ox,
                oy,
                ow,
                56.0,
                28.0,
                WHITE,
                if hover { 0.17 } else { 0.12 } * open_on,
            );
            d.op(
                Shape::Strokes(vec![round(
                    [ox + 28.0, oy + 28.0],
                    [ox + 28.0, oy + 28.0],
                    20.0,
                )]),
                WHITE,
                open_on,
            );
            let k = 22.0 / 370.0;
            let (gx, gy) = (ox + 28.0 - 11.0, oy + 28.0 - 11.0 + 3.865);
            let map = |p: [f32; 2]| [gx + (p[0] - 70.0) * k, gy + (p[1] - 130.0) * k];
            if state == State::Error {
                retry(&mut d, map, k, open_on);
            } else {
                logo(&mut d, map, k, true, BLACK, open_on);
            }
            pill_text(&mut d, &label, &key, kw, ox, oy, open_on, open_on);
            if live && open_on > 0.5 {
                d.hits.push(([ox, oy, ow, 56.0], Hit::Open));
            }
        }

        Frame {
            ops: d.ops,
            opacity,
            hits: d.hits,
        }
    }
}

struct Draw<'a> {
    fonts: &'a mut Fonts,
    s: f32,
    ops: Vec<Op>,
    hits: Vec<([f32; 4], Hit)>,
}

impl Draw<'_> {
    fn run(&mut self, text: &str, style: Style) -> Run {
        self.fonts.run(text, style, self.s)
    }
    fn op(&mut self, shape: Shape, color: Rgb, alpha: f32) {
        if alpha > 0.002 {
            self.ops.push(Op {
                shape,
                color,
                alpha: alpha.min(1.0),
            });
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgb, alpha: f32) {
        self.op(Shape::RRect { x, y, w, h, r }, color, alpha);
    }
    /// `run` with its pen at `x` and its baseline at `baseline`, CSS px.
    fn text(&mut self, run: &Run, x: f32, baseline: f32, color: Rgb, alpha: f32) {
        let (x0, y0) = (
            (x * self.s).round() as i32,
            (baseline * self.s).round() as i32,
        );
        for p in &run.pieces {
            let px = x0 + p.x.round() as i32;
            let glyphs = p
                .quads
                .iter()
                .map(|q| Glyph {
                    x: px + q.x,
                    y: y0 + q.y,
                    w: q.width,
                    h: q.height,
                    ax: q.atlas_x,
                    ay: q.atlas_y,
                })
                .collect();
            self.op(
                Shape::Glyphs {
                    face: p.face,
                    glyphs,
                    shear: p.shear.then_some(y0),
                },
                color,
                alpha,
            );
        }
    }
}

/// The rest of a pill after its dot: the label (line-height normal, centered) and the key chip.
#[allow(clippy::too_many_arguments)]
fn pill_text(
    d: &mut Draw,
    label: &Run,
    key: &Run,
    kw: f32,
    x: f32,
    y: f32,
    label_alpha: f32,
    alpha: f32,
) {
    let top = y + (56.0 - label.normal_height()) / 2.0;
    d.text(
        label,
        x + 66.0,
        label.baseline_normal(top),
        WHITE,
        label_alpha,
    );
    let kx = x + 66.0 + label.width + 18.0 + 2.0;
    d.rrect(kx, y + 15.0, kw, 26.0, 6.0, WHITE, 0.14 * alpha);
    d.text(
        key,
        kx + (kw - key.width) / 2.0,
        key.baseline_in(y + 15.0, 26.0),
        WHITE,
        alpha,
    );
}

/// The player's on/off dot, 10 px from (`x`, `y`): filled when on, a ring when off.
fn mark(d: &mut Draw, x: f32, y: f32, on: bool, alpha: f32) {
    if on {
        d.rrect(x, y, 10.0, 10.0, 5.0, WHITE, alpha);
    } else {
        d.op(
            Shape::Ring {
                x,
                y,
                w: 10.0,
                h: 10.0,
                r: 5.0,
                width: 1.5,
            },
            WHITE,
            0.84 * alpha,
        );
    }
}

/// rpv's glyph (the screen, the play mark, the dot) in its SVG units, through `map`; `k` turns
/// those units into CSS px. The open pill's version is bolder.
fn logo(
    d: &mut Draw,
    map: impl Fn([f32; 2]) -> [f32; 2],
    k: f32,
    open: bool,
    color: Rgb,
    alpha: f32,
) {
    let (stroke, tri, dot) = if open {
        (32.0, 32.0, 38.0)
    } else {
        (30.0, 28.0, 34.0)
    };
    let hw = stroke / 2.0 * k;
    d.op(
        Shape::Strokes(vec![round(map([256.0, 344.0]), map([416.0, 344.0]), hw)]),
        color,
        0.34 * alpha,
    );
    let mut screen = vec![[96.0, 322.0], [96.0, 174.0]];
    quad(&mut screen, [96.0, 152.0], [118.0, 152.0]);
    screen.push([394.0, 152.0]);
    quad(&mut screen, [416.0, 152.0], [416.0, 174.0]);
    screen.push([416.0, 344.0]);
    let mut foot = vec![[96.0, 322.0]];
    quad(&mut foot, [96.0, 344.0], [118.0, 344.0]);
    foot.push([206.0, 344.0]);
    let play = [
        [228.0, 194.0],
        [305.7, 243.9],
        [228.0, 293.9],
        [228.0, 194.0],
    ];
    let mut segs = Vec::new();
    polyline(
        &screen.iter().map(|&p| map(p)).collect::<Vec<_>>(),
        hw,
        &mut segs,
    );
    polyline(
        &foot.iter().map(|&p| map(p)).collect::<Vec<_>>(),
        hw,
        &mut segs,
    );
    polyline(
        &play.iter().map(|&p| map(p)).collect::<Vec<_>>(),
        tri / 2.0 * k,
        &mut segs,
    );
    let c = map([206.0, 344.0]);
    segs.push(round(c, c, dot * k));
    d.op(Shape::Strokes(segs), color, alpha);
}

/// "Try again": a circular arrow, in the same SVG units as the logo.
fn retry(d: &mut Draw, map: impl Fn([f32; 2]) -> [f32; 2], k: f32, alpha: f32) {
    let (c, a, sweep) = svg_arc([372.0, 196.0], [392.0, 300.0], 120.0, true, false);
    let mut segs = Vec::new();
    let hw = 17.0 * k;
    polyline(
        &arc(c, 120.0, a, a + sweep)
            .into_iter()
            .map(&map)
            .collect::<Vec<_>>(),
        hw,
        &mut segs,
    );
    polyline(
        &[
            map([372.0, 140.0]),
            map([372.0, 200.0]),
            map([312.0, 200.0]),
        ],
        hw,
        &mut segs,
    );
    d.op(Shape::Strokes(segs), BLACK, alpha);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_arc_ends_where_the_path_says() {
        let (c, a, sweep) = svg_arc([372.0, 196.0], [392.0, 300.0], 120.0, true, false);
        let at = |t: f32| [c[0] + 120.0 * t.cos(), c[1] + 120.0 * t.sin()];
        let (p, q) = (at(a), at(a + sweep));
        assert!(
            (p[0] - 372.0).abs() < 0.01 && (p[1] - 196.0).abs() < 0.01,
            "{p:?}"
        );
        assert!(
            (q[0] - 392.0).abs() < 0.01 && (q[1] - 300.0).abs() < 0.01,
            "{q:?}"
        );
        assert!(sweep < -PI, "the large arc, counterclockwise: {sweep}");
    }

    #[test]
    fn clicks_follow_the_mock() {
        let mut fonts = Fonts::new();
        let mut scene = Scene::new(Lang::Pt, 0.0);
        let frame = scene.frame(1.0, &mut fonts, 1.0);
        let chip = frame.hits.iter().find(|h| h.1 == Hit::LangChip).unwrap().0;
        assert_eq!(
            scene.press(frame.hit(chip[0] + 1.0, chip[1] + 1.0), 1.0),
            None
        );
        assert!(scene.menu_open);
        let frame = scene.frame(1.1, &mut fonts, 1.0);
        let item = frame
            .hits
            .iter()
            .find(|h| h.1 == Hit::Item(Lang::Ja))
            .unwrap()
            .0;
        // The menu lies over the Install pill: the item wins.
        scene.press(frame.hit(item[0] + 2.0, item[1] + 2.0), 1.1);
        assert_eq!((scene.lang, scene.menu_open), (Lang::Ja, false));
        assert_eq!(scene.press(Some(Hit::DefChip), 1.2), None);
        assert!(!scene.as_default);
        assert_eq!(scene.enter(1.3), Some(Action::Install));
        assert_eq!(scene.state, State::Installing);
        // A failed setup waits a second on screen, then shows the error; retry starts over.
        scene.exit = Some(2);
        scene.frame(1.5, &mut fonts, 1.0);
        assert_eq!(scene.state, State::Installing);
        scene.frame(2.4, &mut fonts, 1.0);
        assert_eq!(scene.state, State::Error);
        assert_eq!(scene.enter(2.5), None, "the pill is not there yet");
        assert_eq!(scene.enter(3.4), Some(Action::Install));
        assert_eq!(
            (scene.state, scene.exit, scene.progress),
            (State::Installing, None, 0.0)
        );
        // Success: the shown progress catches up before "done".
        scene.target = 0.4;
        scene.exit = Some(0);
        let mut now = 3.4;
        while scene.state == State::Installing && now < 10.0 {
            now += 1.0 / 60.0;
            scene.frame(now, &mut fonts, 1.0);
        }
        assert_eq!(scene.state, State::Done);
        assert!(now > 4.4);
        assert_eq!(scene.press(Some(Hit::Close), now), Some(Action::Hide));
        assert_eq!(scene.press(Some(Hit::Close), now), None);
    }

    #[test]
    fn internal_error_codes_map_distinct_localized_subtitles_within_window_width() {
        let mut fonts = Fonts::new();
        let codes = [
            EXIT_EMPTY_PAYLOAD,
            EXIT_TEMP_DIR,
            EXIT_EXTRACT,
            EXIT_LAUNCH,
            EXIT_INTERRUPTED,
        ];
        for lang in Lang::ALL {
            let fallback = Scene::error_subtitle(lang, Some(2));
            let mut seen = std::collections::HashSet::new();
            seen.insert(fallback);
            for code in codes {
                let sub = Scene::error_subtitle(lang, Some(code));
                assert!(!sub.is_empty(), "{lang:?} code {code}");
                assert!(
                    seen.insert(sub),
                    "{lang:?} code {code} duplicated subtitle: {sub}"
                );
                let run = fonts.run(
                    sub,
                    Style {
                        italic: true,
                        ..Style::new(18.0).sc(lang == Lang::Zh)
                    },
                    1.0,
                );
                assert!(
                    run.width <= 680.0,
                    "{lang:?} code {code} subtitle too wide ({:.1} px): {sub}",
                    run.width
                );
            }
        }
    }
}
