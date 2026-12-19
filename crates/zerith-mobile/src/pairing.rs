//! Pairing helpers used by `zerith mobile pair`: the deep link payload and an
//! ASCII/Unicode QR for the terminal (pure Rust, `qrcode` crate without image
//! or svg features).

/// Renders `text` as a terminal QR code using Unicode half blocks
/// (`▀▄█`), one character per two vertical modules, with the quiet zone.
/// Returns an error only if the text is too long for a QR symbol.
pub fn qr_ascii(text: &str) -> Result<String, String> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
        .map_err(|e| format!("não foi possível gerar o QR: {e}"))?;
    let rendered = code
        .render::<qrcode::render::unicode::Dense1x2>()
        .quiet_zone(true)
        .build();
    Ok(rendered)
}

/// Renders `text` as a crisp, self-contained SVG QR code (pure Rust, no extra
/// `qrcode` features needed) with a 4-module white quiet zone.
pub fn qr_svg(text: &str) -> Result<String, String> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
        .map_err(|e| format!("não foi possível gerar o QR: {e}"))?;
    let width = code.width();
    let quiet = 4usize;
    let total = width + quiet * 2;
    let colors = code.to_colors();
    let mut svg = String::with_capacity(colors.len() * 18 + 256);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" shape-rendering=\"crispEdges\">"
    ));
    svg.push_str(&format!(
        "<rect width=\"{total}\" height=\"{total}\" fill=\"#ffffff\"/>"
    ));
    svg.push_str("<path fill=\"#08090c\" d=\"");
    for y in 0..width {
        for x in 0..width {
            if colors[y * width + x] == qrcode::Color::Dark {
                svg.push_str(&format!("M{},{}h1v1h-1z", x + quiet, y + quiet));
            }
        }
    }
    svg.push_str("\"/></svg>");
    Ok(svg)
}

/// The pairing payload as shown to a person: code, gateway URL and deep link.
#[derive(Debug, Clone, PartialEq)]
pub struct PairingDisplay {
    pub code: String,
    pub gateway_url: String,
    pub deep_link: String,
    pub qr: String,
}

/// Builds everything `zerith mobile pair` prints from the local API's answer.
pub fn pairing_display(
    code: &str,
    gateway_url: &str,
    deep_link: &str,
) -> Result<PairingDisplay, String> {
    Ok(PairingDisplay {
        code: crate::util::format_pair_code(code),
        gateway_url: gateway_url.to_string(),
        deep_link: deep_link.to_string(),
        qr: qr_ascii(deep_link)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_is_rendered_as_block_graphics_with_quiet_zone() {
        let link = crate::util::pairing_deep_link("https://pc.example:8443", "ABCD-EFGH");
        let qr = qr_ascii(&link).unwrap();
        assert!(
            qr.chars().any(|c| matches!(c, '▀' | '▄' | '█')),
            "sem blocos: {qr}"
        );
        let lines: Vec<&str> = qr.lines().collect();
        assert!(lines.len() >= 10, "QR pequeno demais: {}", lines.len());
        // Quiet zone: the first column is blank on every line.
        assert!(
            lines
                .iter()
                .all(|l| l.starts_with(' ') || l.starts_with('　') || l.starts_with('\u{3000}')),
            "sem margem: {lines:?}"
        );
        // Every line has the same width (terminal cells).
        let width = lines[0].chars().count();
        assert!(lines.iter().all(|l| l.chars().count() == width));
    }

    #[test]
    fn pairing_display_formats_the_code_and_keeps_the_link() {
        let link = crate::util::pairing_deep_link("https://gw", "abcd-efgh");
        let d = pairing_display("abcd-efgh", "https://gw", &link).unwrap();
        assert_eq!(d.code, "ABCD-EFGH");
        assert_eq!(d.gateway_url, "https://gw");
        assert_eq!(d.deep_link, link);
        assert!(!d.qr.is_empty());
    }

    #[test]
    fn qr_generation_fails_gracefully_for_absurd_input() {
        assert!(qr_ascii(&"x".repeat(10_000)).is_err());
    }
}
