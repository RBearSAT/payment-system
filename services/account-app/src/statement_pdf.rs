//! A monthly statement as a PDF (US Letter), drawn from the same [`MonthView`] as the
//! page. Only `printpdf`'s drawing and its built-in fonts are used: no fonts, images or
//! HTML are loaded, so nothing outside this file decides what's in it.
//!
//! The logo is the print version (navy and gold on paper; the web pages use the reversed
//! one): a bank temple whose third column is a pencil, drawn from the same shapes as
//! `frontend/public/mnb-logo-print.svg`.

use printpdf::{
    BuiltinFont, Color, Line, LinePoint, Mm, Op, PaintMode, PdfDocument, PdfFontHandle, PdfPage,
    PdfSaveOptions, Point, Polygon, PolygonRing, Pt, Rgb, TextItem, WindingOrder,
};

use crate::statements::MonthView;

// US Letter, in points.
const W: f32 = 612.0;
const H: f32 = 792.0;
const LEFT: f32 = 48.0;
const RIGHT: f32 = W - 48.0;
const BOTTOM: f32 = 64.0;
const ROW: f32 = 15.0;

const NAVY: u32 = 0x1b2a4a;
const GOLD: u32 = 0xd4a63a;
const GOLD_DARK: u32 = 0xb8892a;
const INK: u32 = 0x1f2430;
const MUTED: u32 = 0x6b7280;
const RULE: u32 = 0xd9d4c7;
const PAPER: u32 = 0xf7f3ea;
const GREEN: u32 = 0x1f7a3a;

fn rgb(hex: u32) -> Color {
    let c = |shift: u32| ((hex >> shift) & 0xff) as f32 / 255.0;
    Color::Rgb(Rgb {
        r: c(16),
        g: c(8),
        b: c(0),
        icc_profile: None,
    })
}

/// What the built-in fonts can show: printable ASCII; the page's few typographic marks
/// become their plain forms, anything else a "?".
fn plain(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '·' | '–' | '—' | '−' => '-',
            '‘' | '’' => '\'',
            '“' | '”' => '"',
            '…' => '.',
            c if c == ' ' || c.is_ascii_graphic() => c,
            _ => '?',
        })
        .collect()
}

/// About how wide `s` is in Helvetica at `size` (the digits, separators and signs an
/// amount has are exact; other letters are averaged).
fn width(s: &str, size: f32) -> f32 {
    let units: u32 = s
        .chars()
        .map(|c| match c {
            '0'..='9' => 556,
            '.' | ',' | ' ' => 278,
            '-' => 333,
            '+' => 584,
            'i' | 'l' | 'j' | '\'' | '|' => 222,
            'f' | 't' | 'r' | 'I' => 300,
            'm' | 'w' | 'M' | 'W' => 833,
            c if c.is_ascii_uppercase() => 667,
            _ => 520,
        })
        .sum();
    units as f32 * size / 1000.0
}

/// `s`, cut with "..." to fit `max` points.
fn fit(s: &str, size: f32, max: f32) -> String {
    let s = plain(s);
    if width(&s, size) <= max {
        return s;
    }
    let mut out = String::new();
    for c in s.chars() {
        if width(&out, size) + width(&format!("{c}..."), size) > max {
            break;
        }
        out.push(c);
    }
    out.push_str("...");
    out
}

struct Canvas {
    ops: Vec<Op>,
}

impl Canvas {
    fn new() -> Self {
        Self { ops: Vec::new() }
    }

    fn text(&mut self, x: f32, y: f32, font: BuiltinFont, size: f32, color: u32, s: &str) {
        self.ops.extend([
            Op::StartTextSection,
            Op::SetTextCursor {
                pos: Point { x: Pt(x), y: Pt(y) },
            },
            Op::SetFont {
                font: PdfFontHandle::Builtin(font),
                size: Pt(size),
            },
            Op::SetFillColor { col: rgb(color) },
            Op::ShowText {
                items: vec![TextItem::Text(plain(s))],
            },
            Op::EndTextSection,
        ]);
    }

    /// Text whose right edge is at `x`.
    fn text_right(&mut self, x: f32, y: f32, font: BuiltinFont, size: f32, color: u32, s: &str) {
        let s = plain(s);
        self.text(x - width(&s, size), y, font, size, color, &s);
    }

    fn shape(&mut self, points: &[(f32, f32)], color: u32) {
        self.ops.push(Op::SetFillColor { col: rgb(color) });
        self.ops.push(Op::DrawPolygon {
            polygon: Polygon {
                rings: vec![PolygonRing {
                    points: points
                        .iter()
                        .map(|&(x, y)| LinePoint {
                            p: Point { x: Pt(x), y: Pt(y) },
                            bezier: false,
                        })
                        .collect(),
                }],
                mode: PaintMode::Fill,
                winding_order: WindingOrder::NonZero,
            },
        });
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        self.shape(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)], color);
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, thickness: f32, color: u32) {
        self.ops.extend([
            Op::SetOutlineColor { col: rgb(color) },
            Op::SetOutlineThickness { pt: Pt(thickness) },
            Op::DrawLine {
                line: Line {
                    points: vec![
                        LinePoint {
                            p: Point {
                                x: Pt(x1),
                                y: Pt(y1),
                            },
                            bezier: false,
                        },
                        LinePoint {
                            p: Point {
                                x: Pt(x2),
                                y: Pt(y2),
                            },
                            bezier: false,
                        },
                    ],
                    is_closed: false,
                },
            },
        ]);
    }

    /// The print logo, `size` points square, its top-left corner at (x, top).
    fn logo(&mut self, x: f32, top: f32, size: f32) {
        // The SVG's 64-unit box, y down, mapped onto the page (y up).
        let k = size / 64.0;
        let p = |ux: f32, uy: f32| (x + ux * k, top - uy * k);
        let r = |c: &mut Canvas, ux: f32, uy: f32, uw: f32, uh: f32, color: u32| {
            let (x0, y0) = p(ux, uy + uh);
            c.rect(x0, y0, uw * k, uh * k, color);
        };
        // Pediment, entablature and its gold rule.
        self.shape(&[p(32.0, 4.0), p(60.0, 19.0), p(4.0, 19.0)], NAVY);
        r(self, 6.0, 20.0, 52.0, 5.0, NAVY);
        r(self, 6.0, 22.0, 52.0, 0.9, GOLD);
        // The gold coin in the pediment.
        let coin: Vec<(f32, f32)> = (0..24)
            .map(|i| {
                let a = i as f32 * std::f32::consts::TAU / 24.0;
                p(32.0 + 3.6 * a.cos(), 13.5 + 3.6 * a.sin())
            })
            .collect();
        self.shape(&coin, GOLD);
        // Three stone columns: capital, shaft, base.
        for cx in [10.0, 21.0, 46.0] {
            r(self, cx, 26.0, 8.0, 2.0, NAVY);
            r(self, cx + 1.0, 28.0, 6.0, 21.0, NAVY);
            r(self, cx, 49.0, 8.0, 2.0, NAVY);
        }
        // The pencil: eraser, ferrule, body with its stripe, wood, graphite point.
        r(self, 35.0, 26.0, 6.0, 3.0, 0xe07a7a);
        r(self, 35.0, 29.0, 6.0, 2.0, 0xa9b1bd);
        r(self, 35.0, 31.0, 6.0, 14.0, GOLD);
        r(self, 37.4, 31.0, 1.2, 14.0, GOLD_DARK);
        self.shape(&[p(35.0, 45.0), p(41.0, 45.0), p(38.0, 50.2)], 0xecd3a6);
        self.shape(&[p(37.0, 48.5), p(39.0, 48.5), p(38.0, 50.2)], NAVY);
        // Steps.
        r(self, 6.0, 51.0, 52.0, 4.0, NAVY);
        r(self, 2.0, 56.0, 60.0, 4.0, NAVY);
    }
}

// The lines table's columns.
const C_DATE: f32 = LEFT;
const C_WHAT: f32 = LEFT + 52.0;
const C_AMOUNT: f32 = RIGHT - 92.0;
const C_BALANCE: f32 = RIGHT;

fn table_head(c: &mut Canvas, y: f32, v: &MonthView) {
    c.rect(LEFT - 4.0, y - 5.0, RIGHT - LEFT + 8.0, 17.0, NAVY);
    let f = BuiltinFont::HelveticaBold;
    c.text(C_DATE, y, f, 8.5, PAPER, "DATE");
    c.text(C_WHAT, y, f, 8.5, PAPER, "DESCRIPTION");
    c.text_right(C_AMOUNT, y, f, 8.5, PAPER, "AMOUNT");
    c.text_right(
        C_BALANCE,
        y,
        f,
        8.5,
        PAPER,
        if v.is_card { "OWED" } else { "BALANCE" },
    );
}

/// The top of every page after the first.
fn continued(c: &mut Canvas, v: &MonthView) -> f32 {
    c.logo(LEFT, H - 40.0, 26.0);
    c.text(
        LEFT + 34.0,
        H - 58.0,
        BuiltinFont::TimesBold,
        12.0,
        NAVY,
        "MOCK NATIONAL BANK",
    );
    c.text_right(
        RIGHT,
        H - 58.0,
        BuiltinFont::Helvetica,
        9.0,
        MUTED,
        &format!("{} - {} (continued)", v.account_ref, v.label),
    );
    c.line(LEFT, H - 72.0, RIGHT, H - 72.0, 0.6, RULE);
    H - 96.0
}

fn footer(c: &mut Canvas, v: &MonthView, page: usize, pages: usize) {
    c.line(LEFT, 44.0, RIGHT, 44.0, 0.6, RULE);
    c.text(
        LEFT,
        32.0,
        BuiltinFont::Helvetica,
        7.5,
        MUTED,
        &format!(
            "{} - {}. Not a real bank: demonstration money only. Generated {}.",
            v.bank, v.motto, v.generated
        ),
    );
    c.text_right(
        RIGHT,
        32.0,
        BuiltinFont::Helvetica,
        7.5,
        MUTED,
        &format!("Page {page} of {pages}"),
    );
}

/// The first page's top: logo, wordmark, the statement's month, the account, the totals
/// and the notes. Returns where the lines table starts.
fn first_page(c: &mut Canvas, v: &MonthView) -> f32 {
    // A paper-coloured band across the top, with a gold rule under it.
    c.rect(0.0, H - 118.0, W, 118.0, PAPER);
    c.rect(0.0, H - 120.0, W, 2.0, GOLD);
    c.logo(LEFT, H - 30.0, 64.0);
    let wx = LEFT + 76.0;
    c.text(
        wx,
        H - 52.0,
        BuiltinFont::TimesItalic,
        14.0,
        GOLD_DARK,
        "Mock",
    );
    c.text(
        wx,
        H - 74.0,
        BuiltinFont::TimesBold,
        22.0,
        NAVY,
        "NATIONAL BANK",
    );
    c.text(
        wx,
        H - 90.0,
        BuiltinFont::Helvetica,
        7.5,
        GOLD_DARK,
        "TRUSTED SINCE NEVER",
    );
    c.text_right(
        RIGHT,
        H - 50.0,
        BuiltinFont::HelveticaBold,
        9.0,
        MUTED,
        "MONTHLY STATEMENT",
    );
    c.text_right(
        RIGHT,
        H - 72.0,
        BuiltinFont::TimesBold,
        20.0,
        NAVY,
        &v.label,
    );
    c.text_right(RIGHT, H - 88.0, BuiltinFont::Helvetica, 9.0, INK, &v.period);
    c.text_right(
        RIGHT,
        H - 102.0,
        BuiltinFont::HelveticaOblique,
        8.5,
        if v.is_final { GREEN } else { GOLD_DARK },
        &v.status,
    );

    // The account, on the left.
    let mut y = H - 150.0;
    c.text(LEFT, y, BuiltinFont::HelveticaBold, 8.0, MUTED, "ACCOUNT");
    y -= 16.0;
    c.text(
        LEFT,
        y,
        BuiltinFont::HelveticaBold,
        12.0,
        INK,
        &fit(&v.name, 12.0, 260.0),
    );
    y -= 14.0;
    c.text(
        LEFT,
        y,
        BuiltinFont::Helvetica,
        9.0,
        INK,
        &format!("{} - {} - {}", v.kind, v.number, v.account_ref),
    );
    if !v.product.is_empty() {
        y -= 13.0;
        c.text(
            LEFT,
            y,
            BuiltinFont::Helvetica,
            8.5,
            MUTED,
            &fit(&v.product, 8.5, 270.0),
        );
    }
    y -= 13.0;
    c.text(
        LEFT,
        y,
        BuiltinFont::Helvetica,
        8.5,
        MUTED,
        &format!("Amounts in {}", v.currency),
    );
    let account_bottom = y;

    // The totals, on the right, in a box.
    let bx = 330.0;
    let rows = v.summary.len() as f32;
    let top = H - 140.0;
    let bh = 22.0 + rows * 16.0;
    c.rect(bx, top - bh, RIGHT - bx, bh, 0xfbf8f1);
    c.rect(bx, top - bh, 3.0, bh, GOLD);
    c.text(
        bx + 14.0,
        top - 16.0,
        BuiltinFont::HelveticaBold,
        8.0,
        MUTED,
        "SUMMARY",
    );
    let mut sy = top - 34.0;
    for s in &v.summary {
        if s.total {
            c.line(bx + 14.0, sy + 11.0, RIGHT - 12.0, sy + 11.0, 0.6, RULE);
        }
        let f = if s.total {
            BuiltinFont::HelveticaBold
        } else {
            BuiltinFont::Helvetica
        };
        c.text(bx + 14.0, sy, f, 9.5, INK, &s.label);
        c.text_right(
            RIGHT - 12.0,
            sy,
            f,
            9.5,
            if s.total { NAVY } else { INK },
            &s.amount,
        );
        sy -= 16.0;
    }

    // The notes, full width, under both.
    let mut y = account_bottom.min(top - bh) - 24.0;
    for n in &v.notes {
        c.text(
            LEFT,
            y,
            BuiltinFont::Helvetica,
            8.5,
            INK,
            &fit(n, 8.5, RIGHT - LEFT),
        );
        y -= 13.0;
    }
    y - 14.0
}

/// The statement as a PDF file.
pub fn render(v: &MonthView) -> Vec<u8> {
    let mut pages: Vec<Canvas> = Vec::new();
    let mut c = Canvas::new();
    let mut y = first_page(&mut c, v);
    table_head(&mut c, y, v);
    y -= ROW + 4.0;
    if v.lines.is_empty() {
        c.text(
            C_WHAT,
            y,
            BuiltinFont::HelveticaOblique,
            9.0,
            MUTED,
            "Nothing was posted this month.",
        );
    }
    for (i, l) in v.lines.iter().enumerate() {
        if y < BOTTOM {
            pages.push(c);
            c = Canvas::new();
            y = continued(&mut c, v);
            table_head(&mut c, y, v);
            y -= ROW + 4.0;
        }
        if i % 2 == 1 {
            c.rect(LEFT - 4.0, y - 4.0, RIGHT - LEFT + 8.0, ROW, 0xfbf8f1);
        }
        let what = match &l.instruction_id {
            Some(id) => format!("{} #{id}", l.what),
            None => l.what.clone(),
        };
        c.text(C_DATE, y, BuiltinFont::Helvetica, 9.0, MUTED, &l.date);
        c.text(
            C_WHAT,
            y,
            BuiltinFont::Helvetica,
            9.0,
            INK,
            &fit(&what, 9.0, C_AMOUNT - C_WHAT - 70.0),
        );
        let amount = if l.is_credit && !v.is_card {
            format!("+{}", l.amount)
        } else {
            l.amount.clone()
        };
        c.text_right(
            C_AMOUNT,
            y,
            BuiltinFont::Helvetica,
            9.0,
            if l.is_credit { GREEN } else { INK },
            &amount,
        );
        c.text_right(C_BALANCE, y, BuiltinFont::Helvetica, 9.0, INK, &l.balance);
        y -= ROW;
    }
    if v.truncated {
        y -= 4.0;
        c.text(
            C_WHAT,
            y.max(BOTTOM - 8.0),
            BuiltinFont::HelveticaOblique,
            8.5,
            MUTED,
            "Only the first lines are listed here; the summary counts them all.",
        );
    }
    pages.push(c);

    let total = pages.len();
    let pdf_pages = pages
        .into_iter()
        .enumerate()
        .map(|(i, mut c)| {
            footer(&mut c, v, i + 1, total);
            PdfPage::new(Mm(215.9), Mm(279.4), c.ops)
        })
        .collect();
    let mut warnings = Vec::new();
    PdfDocument::new(&plain(&format!(
        "{} statement {} {}",
        v.bank, v.account_ref, v.month
    )))
    .with_pages(pdf_pages)
    .save(&PdfSaveOptions::default(), &mut warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statements::{LineView, SummaryRow};

    fn sample(lines: usize) -> MonthView {
        MonthView {
            bank: "Mock National Bank".into(),
            motto: "Trusted since never".into(),
            account_ref: "ACC-00000012".into(),
            name: "Alice checking".into(),
            kind: "Checking deposit".into(),
            number: "XXXXXX0007".into(),
            currency: "USD".into(),
            product: "Basic Checking v1: 0.50% APY · no monthly fee".into(),
            is_card: false,
            month: "2026-11".into(),
            label: "November 2026".into(),
            period: "November 1 to November 30, 2026".into(),
            is_final: true,
            status: "Final statement".into(),
            summary: vec![
                SummaryRow {
                    label: "Opening balance".into(),
                    amount: "10,000.00".into(),
                    total: false,
                },
                SummaryRow {
                    label: "Closing balance".into(),
                    amount: "10,004.12".into(),
                    total: true,
                },
            ],
            notes: vec!["Interest: 4.12 earned over 30 days.".into()],
            lines: (0..lines)
                .map(|i| LineView {
                    date: "Nov 03".into(),
                    what: format!("Payment out — line {i}"),
                    instruction_id: Some(i.to_string()),
                    amount: "-12.50".into(),
                    is_credit: false,
                    balance: "9,987.50".into(),
                })
                .collect(),
            truncated: false,
            generated: "2026-12-05".into(),
            pdf_name: "MNB-ACC-00000012-2026-11.pdf".into(),
        }
    }

    #[test]
    fn a_pdf_with_its_pages() {
        let one = render(&sample(3));
        assert!(one.starts_with(b"%PDF-"), "not a PDF");
        let many = render(&sample(120));
        assert!(many.len() > one.len());
    }

    /// `STATEMENT_PDF_OUT=dir cargo test -p account-app sample_files` writes two samples
    /// to look at (one page, and several).
    #[test]
    fn sample_files() {
        if let Some(dir) = std::env::var_os("STATEMENT_PDF_OUT") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::write(dir.join("statement-short.pdf"), render(&sample(6))).unwrap();
            let mut card = sample(70);
            card.is_card = true;
            card.status = "Month to date, through December 5, 2026: not final".into();
            card.is_final = false;
            std::fs::write(dir.join("statement-long.pdf"), render(&card)).unwrap();
        }
    }

    #[test]
    fn only_what_the_fonts_show() {
        assert_eq!(plain("a · b — c ü"), "a - b - c ?");
        assert!(fit("a very long description indeed", 9.0, 60.0).ends_with("..."));
        assert_eq!(fit("short", 9.0, 200.0), "short");
        assert!((width("1,234.56", 10.0) - 38.92).abs() < 0.01);
    }
}
