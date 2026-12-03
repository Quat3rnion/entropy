use clap::{Args, ValueEnum};
use ratatui::{
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Borders},
};
use serde::Deserialize;
use std::{
    borrow::Cow,
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Default, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Skin {
    #[default]
    WorkshopPowerline,
    FieldConsole,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Theme {
    #[default]
    Night,
    Day,
    #[value(alias = "firehouse-night")]
    #[serde(alias = "firehouse-night")]
    Firehouse,
    FirehouseDay,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Glyphs {
    #[default]
    Auto,
    Nerd,
    Unicode,
    Ascii,
}

#[derive(Args, Default)]
pub(crate) struct Overrides {
    /// Layout: Workshop Powerline (default) or Field Console.
    #[arg(long, value_enum)]
    skin: Option<Skin>,
    /// Colour palette (default: night).
    #[arg(long, value_enum)]
    theme: Option<Theme>,
    /// Terminal glyphs (auto never assumes a Nerd Font).
    #[arg(long, value_enum)]
    glyphs: Option<Glyphs>,
    /// Use a static activity indicator.
    #[arg(long)]
    no_motion: bool,
    /// Use the terminal's default colours.
    #[arg(long)]
    no_color: bool,
    /// Limit the palette to 16 terminal colours.
    #[arg(long)]
    ansi16: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    skin: Skin,
    theme: Theme,
    glyphs: Glyphs,
    motion: Option<bool>,
}

impl Config {
    pub(super) fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        match fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|err| format!("{}: {err}", path.display()).into())
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("{}: {err}", path.display()).into()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorMode {
    None,
    Ansi16,
    Ansi256,
    Rgb,
}

impl ColorMode {
    pub(super) fn detect(no_color: bool, ansi16: bool, term: &str, colorterm: &str) -> Self {
        if no_color || term == "dumb" {
            Self::None
        } else if ansi16 {
            Self::Ansi16
        } else if matches!(colorterm, "truecolor" | "24bit") {
            Self::Rgb
        } else if term.contains("256color") {
            Self::Ansi256
        } else {
            Self::Ansi16
        }
    }
}

impl Overrides {
    pub(super) fn resolve(
        self,
        config: Config,
        term: &str,
        locale: &str,
        colorterm: &str,
        no_color: bool,
    ) -> Display {
        let colors = ColorMode::detect(no_color || self.no_color, self.ansi16, term, colorterm);
        let glyphs = match self.glyphs.unwrap_or(config.glyphs) {
            Glyphs::Auto
                if term == "dumb"
                    || matches!(locale.to_ascii_uppercase().as_str(), "C" | "POSIX") =>
            {
                Glyphs::Ascii
            }
            Glyphs::Auto => Glyphs::Unicode,
            value => value,
        };
        Display {
            skin: self.skin.unwrap_or(config.skin),
            glyphs,
            motion: !self.no_motion && config.motion.unwrap_or(true),
            palette: Palette::new(self.theme.unwrap_or(config.theme), colors),
            mouse: term != "dumb",
        }
    }

    pub(crate) fn load(self) -> Result<Display, Box<dyn std::error::Error>> {
        let config_dir = env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| Path::new(dir).is_absolute())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|dir| PathBuf::from(dir).join(".config")));
        let config = match config_dir {
            Some(dir) => Config::load(&dir.join("entropy/tui.toml"))?,
            None => Config::default(),
        };
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|key| env::var(key).ok().filter(|value| !value.is_empty()))
            .unwrap_or_default();
        Ok(self.resolve(
            config,
            &env::var("TERM").unwrap_or_default(),
            &locale,
            &env::var("COLORTERM").unwrap_or_default(),
            env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
        ))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Text,
    Muted,
    Accent,
    Ok,
    Warn,
    Bad,
    Info,
    Review,
    Bg,
    Surface,
    Raised,
    Line,
    OnAccent,
    Chart1,
    Chart2,
    Chart3,
    Chart4,
    Chart5,
    Chart6,
}

const TONE_COUNT: usize = Tone::Chart6 as usize + 1;

// In Tone order. Source: DESIGN.md and web/src/lib/themes.js.
const NIGHT: [u32; TONE_COUNT] = [
    0xece8f5, 0xa79dbd, 0xb69cff, 0x3ddc97, 0xf5b544, 0xff6b7a, 0x6cb8f5, 0xe8a6f2, 0x0d0a14,
    0x15111f, 0x1e182b, 0x706390, 0x160d2c, 0xb69cff, 0x6cb8f5, 0x3ddc97, 0xf5b544, 0xe8a6f2,
    0xff6b7a,
];
const DAY: [u32; TONE_COUNT] = [
    0x1b1430, 0x5b5070, 0x5b2bb5, 0x0f7a4f, 0xa35f00, 0xc2283b, 0x1f74bd, 0x8a2f9a, 0xf6f4fb,
    0xffffff, 0xf0ecf8, 0x8e83a7, 0xffffff, 0x5b2bb5, 0x1f74bd, 0x0f7a4f, 0xa35f00, 0x8a2f9a,
    0xc2283b,
];
const FIRE: [u32; TONE_COUNT] = [
    0xf0f0f2, 0xbfc1c7, 0xff5a47, 0x52d58c, 0xffcf33, 0xff7aa2, 0x5eaaff, 0xe2b45c, 0x141416,
    0x1c1c1f, 0x26262a, 0x7a7a84, 0x1a0604, 0xff5a47, 0x5eaaff, 0x52d58c, 0xffcf33, 0xe2b45c,
    0xc9f23a,
];
const FIRE_DAY: [u32; TONE_COUNT] = [
    0x1c1b1d, 0x48464b, 0xc4122c, 0x17703a, 0x855400, 0xa8124f, 0x0b55c8, 0x785512, 0xf3f1ee,
    0xffffff, 0xebe7e2, 0x86817a, 0xffffff, 0xc4122c, 0x0b55c8, 0x17703a, 0x9a6a00, 0x785512,
    0x5f7d00,
];

#[derive(Clone, Copy)]
pub(super) struct Palette([Option<Color>; TONE_COUNT]);

impl Palette {
    fn new(theme: Theme, mode: ColorMode) -> Self {
        use Color::*;
        let named = if matches!(theme, Theme::Day | Theme::FirehouseDay) {
            [
                Black, DarkGray, Magenta, Green, Red, Red, Blue, Magenta, White, White, Gray,
                DarkGray, White, Magenta, Blue, Green, Red, Magenta, Red,
            ]
        } else {
            [
                White,
                Gray,
                LightMagenta,
                LightGreen,
                LightYellow,
                LightRed,
                LightBlue,
                LightMagenta,
                Black,
                Black,
                Black,
                Gray,
                Black,
                LightMagenta,
                LightBlue,
                LightGreen,
                LightYellow,
                LightMagenta,
                LightRed,
            ]
        };
        let mut named = named;
        match theme {
            Theme::Firehouse => {
                named[Tone::Accent as usize] = LightRed;
                named[Tone::Chart1 as usize] = LightRed;
                named[Tone::Chart5 as usize] = LightYellow;
                named[Tone::Chart6 as usize] = LightGreen;
            }
            Theme::FirehouseDay => {
                named[Tone::Accent as usize] = Red;
                named[Tone::Chart1 as usize] = Red;
                named[Tone::Chart6 as usize] = Green;
            }
            _ => {}
        }
        let tokens = match theme {
            Theme::Night => NIGHT,
            Theme::Day => DAY,
            Theme::Firehouse => FIRE,
            Theme::FirehouseDay => FIRE_DAY,
        };
        Self(std::array::from_fn(|i| {
            let rgb = (
                (tokens[i] >> 16) as u8,
                (tokens[i] >> 8) as u8,
                tokens[i] as u8,
            );
            match mode {
                ColorMode::None => None,
                ColorMode::Ansi16 => Some(named[i]),
                ColorMode::Ansi256 => Some(Indexed(xterm(rgb))),
                ColorMode::Rgb => Some(Rgb(rgb.0, rgb.1, rgb.2)),
            }
        }))
    }

    pub(super) fn ink(self, tone: Tone) -> Style {
        let style = Style::default();
        self.0[tone as usize].map_or(style, |color| style.fg(color))
    }

    pub(super) fn paint(self, fg: Tone, bg: Tone) -> Style {
        let style = self.ink(fg);
        self.0[bg as usize].map_or(style, |color| style.bg(color))
    }

    pub(super) fn base(self) -> Style {
        self.paint(Tone::Text, Tone::Bg)
    }
}

// Match the fixed xterm cube and grey ramp, not the user's configurable first 16 slots.
fn xterm(rgb: (u8, u8, u8)) -> u8 {
    const STEPS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    (16..=255)
        .min_by_key(|&index| {
            let (r, g, b) = if index < 232 {
                let i = (index - 16) as usize;
                (STEPS[i / 36], STEPS[i / 6 % 6], STEPS[i % 6])
            } else {
                let shade = 8 + i32::from(index - 232) * 10;
                (shade, shade, shade)
            };
            (r - i32::from(rgb.0)).pow(2)
                + (g - i32::from(rgb.1)).pow(2)
                + (b - i32::from(rgb.2)).pow(2)
        })
        .unwrap_or(16)
}

#[derive(Clone, Copy)]
pub(crate) struct Display {
    pub(super) skin: Skin,
    pub(super) glyphs: Glyphs,
    pub(super) motion: bool,
    pub(super) palette: Palette,
    pub(super) mouse: bool,
}

const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

impl Display {
    #[cfg(test)]
    pub(super) fn testing(theme: Theme, colors: ColorMode) -> Self {
        Self {
            skin: Skin::default(),
            glyphs: Glyphs::Unicode,
            motion: true,
            palette: Palette::new(theme, colors),
            mouse: false,
        }
    }

    pub(super) fn workshop(self) -> bool {
        self.skin == Skin::WorkshopPowerline
    }

    pub(super) fn choose(
        self,
        nerd: &'static str,
        unicode: &'static str,
        ascii: &'static str,
    ) -> &'static str {
        match self.glyphs {
            Glyphs::Nerd => nerd,
            Glyphs::Ascii => ascii,
            _ => unicode,
        }
    }

    pub(super) fn dot(self) -> &'static str {
        self.choose(" · ", " · ", " | ")
    }

    pub(super) fn text<'a>(self, text: &'a str) -> Cow<'a, str> {
        if !text.chars().any(|c| self.replaces(c)) {
            return Cow::Borrowed(text);
        }
        let mut output = String::new();
        for c in text.chars() {
            if c.is_control() && c != '\n' {
                output.push(' ');
            } else if self.glyphs == Glyphs::Ascii && !c.is_ascii() {
                output.extend(c.escape_unicode());
            } else {
                output.push(c);
            }
        }
        Cow::Owned(output)
    }

    fn replaces(self, c: char) -> bool {
        c.is_control() && c != '\n' || self.glyphs == Glyphs::Ascii && !c.is_ascii()
    }

    pub(super) fn inline(self, text: &str) -> String {
        self.text(text).replace('\n', " ")
    }

    pub(super) fn block(self, title: &str, borders: Borders, tone: Tone) -> Block<'static> {
        let block = Block::default()
            .borders(borders)
            .border_set(if self.glyphs == Glyphs::Ascii {
                ASCII_BORDER
            } else if self.workshop() {
                border::ROUNDED
            } else {
                border::PLAIN
            })
            .border_style(self.palette.ink(tone))
            .title_style(self.palette.ink(Tone::Text).add_modifier(Modifier::BOLD));
        if title.is_empty() {
            block
        } else {
            block.title(format!(" {} ", self.inline(title)))
        }
    }

    pub(super) fn panel(self, title: &str) -> Block<'static> {
        self.block(title, self.borders(), Tone::Line)
    }

    pub(super) fn borders(self) -> Borders {
        if self.workshop() {
            Borders::ALL
        } else {
            Borders::TOP
        }
    }

    pub(super) fn chip(self, key: &str, tone: Tone) -> Span<'static> {
        if self.workshop() {
            self.key_chip(key, tone)
        } else {
            Span::styled(
                key.to_owned(),
                self.palette.ink(Tone::Text).add_modifier(Modifier::BOLD),
            )
        }
    }

    pub(super) fn key_chip(self, key: &str, tone: Tone) -> Span<'static> {
        Span::styled(
            format!("[{key}]"),
            self.palette
                .paint(tone, Tone::Raised)
                .add_modifier(Modifier::BOLD),
        )
    }

    pub(super) fn approval_panel(self) -> Block<'static> {
        self.block("Approval required", Borders::ALL, Tone::Warn)
            .border_set(if self.glyphs == Glyphs::Ascii {
                ASCII_BORDER
            } else {
                border::ROUNDED
            })
            .style(self.palette.paint(Tone::Text, Tone::Surface))
    }

    pub(super) fn segments(self, segments: &[(&str, Tone, Tone)], width: u16) -> Line<'static> {
        let width = usize::from(width);
        let mut line = Line::default();
        let mut used = 0;
        for (i, &(label, fg, bg)) in segments.iter().enumerate() {
            let (left, right, spacer) = if self.workshop() {
                (
                    self.choose("\u{e0b2}", "◀", "["),
                    self.choose("\u{e0b0}", "▶", "]"),
                    if width >= 80 { " " } else { "" },
                )
            } else {
                (if i == 0 { "" } else { " | " }, "", "")
            };
            let chrome = Line::from(format!("{left}{spacer}{spacer}{right}")).width();
            let remaining = width.saturating_sub(used);
            if remaining <= chrome {
                break;
            }
            let label = self.inline(label);
            let label = fit(&label, remaining - chrome, self.choose("…", "…", "~"));
            let cap_style = self
                .palette
                .ink(if self.workshop() && self.glyphs == Glyphs::Nerd {
                    bg
                } else {
                    fg_for_outline(fg)
                });
            let body_style = if self.workshop() {
                self.palette.paint(fg, bg)
            } else {
                self.palette.ink(if i == 3 { fg } else { Tone::Text })
            };
            used += chrome + Line::from(label.as_ref()).width();
            line.spans.extend([
                Span::styled(left, cap_style),
                Span::styled(
                    format!("{spacer}{label}{spacer}"),
                    if i == 0 {
                        body_style.add_modifier(Modifier::BOLD)
                    } else {
                        body_style
                    },
                ),
                Span::styled(right, cap_style),
            ]);
        }
        line
    }
}

// Ratatui measures terminal cells (not scalar values). Truncate only labels, never data.
pub(super) fn fit<'a>(text: &'a str, width: usize, ellipsis: &str) -> Cow<'a, str> {
    let span = Span::raw(text);
    if span.width() <= width {
        return Cow::Borrowed(text);
    }
    if width == 0 {
        return Cow::Borrowed("");
    }
    let mut left = width - 1;
    let mut output = String::new();
    for grapheme in span.styled_graphemes(Style::default()) {
        let cells = Span::raw(grapheme.symbol).width();
        if cells > left {
            break;
        }
        left -= cells;
        output.push_str(grapheme.symbol);
    }
    output.push_str(ellipsis);
    Cow::Owned(output)
}

fn fg_for_outline(fg: Tone) -> Tone {
    if matches!(fg, Tone::OnAccent) {
        Tone::Accent
    } else {
        fg
    }
}
