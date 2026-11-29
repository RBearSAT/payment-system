//! The few pages still drawn on the server, now that the React frontend (`frontend/`)
//! draws every other one: Identity's sign-in, and the error pages a browser gets for a
//! path nobody draws, or a component that's down. No template engine: each is a
//! handful of lines, and every value that goes in is escaped with [`escape`].
//!
//! They use the frontend's stylesheet, which the Bank also serves at `/static/style.css`
//! (`frontend/src/style.css`, compiled into the Bank).

/// `text`, safe inside HTML text or a double-quoted attribute.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A whole page: the Bank's header, then `content` (already HTML, its values escaped).
///
/// - `title`: the tab's, before " · Bank".
/// - `theme`: the body's `theme-{theme}` class.
/// - `badge`: the component's name beside "Bank", if any.
/// - `nav`: the header's links (already HTML).
pub fn page(title: &str, theme: &str, badge: Option<&str>, nav: &str, content: &str) -> String {
    let badge = badge
        .map(|b| format!(r#"<span class="app-badge">{}</span>"#, escape(b)))
        .unwrap_or_default();
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{title} · Bank</title>
  <link rel="stylesheet" href="/static/style.css">
</head>
<body class="theme-{theme}">
  <header>
    <a class="brand" href="/" title="Bank: every function">Bank</a>
    {badge}
    <nav>{nav}</nav>
  </header>
  <main>
{content}
  </main>
</body>
</html>
"#,
        title = escape(title),
        theme = escape(theme),
    )
}

/// The header links of a signed-in page: Your account and Sign out.
pub const SIGNED_IN_NAV: &str = r#"<a href="/identity/account">Your account</a><form method="post" action="/identity/sign-out" class="inline-form"><button class="small secondary">Sign out</button></form>"#;

/// An error page: what went wrong, and a way back.
pub fn error_page(
    status: u16,
    title: &str,
    message: &str,
    theme: &str,
    badge: Option<&str>,
    back: (&str, &str),
) -> String {
    let content = format!(
        r#"<section class="card">
  <h1>{} <span class="muted">({status})</span></h1>
  <p>{}</p>
  <p><a href="{}">← Back to {}</a></p>
</section>"#,
        escape(title),
        escape(message),
        escape(back.0),
        escape(back.1),
    );
    page(title, theme, badge, SIGNED_IN_NAV, &content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_everything_that_could_break_out() {
        assert_eq!(
            escape(r#"<script>"a" & 'b'</script>"#),
            "&lt;script&gt;&quot;a&quot; &amp; &#39;b&#39;&lt;/script&gt;"
        );
        assert_eq!(escape("plain words"), "plain words");
    }

    #[test]
    fn an_error_page_escapes_what_it_is_given() {
        let html = error_page(
            404,
            "Not <found>",
            "x\"y",
            "money",
            Some("M&M"),
            ("/m", "Money"),
        );
        assert!(html.contains("Not &lt;found&gt; · Bank"));
        assert!(html.contains("x&quot;y"));
        assert!(html.contains("M&amp;M"));
        assert!(html.contains(r#"<body class="theme-money">"#));
        assert!(!html.contains("<found>"));
    }
}
