//! Les couleurs de Mirette, écrites une seule fois : la fenêtre les lit d'ici, la page du téléphone les reçoit à la place de `/*jetons*/`.
pub type Rgb = [u8; 3];
pub const FOND: Rgb = [0x0e, 0x14, 0x16];
pub const PLAN: Rgb = [0x1a, 0x23, 0x26];
pub const LEVE: Rgb = [0x26, 0x32, 0x36];
pub const HAUT: Rgb = [0x34, 0x43, 0x48];
/// Petites graduations.
pub const FIN: Rgb = [0x4c, 0x5b, 0x60];
pub const TEXTE: Rgb = [0xea, 0xf0, 0xef];
pub const DOUX: Rgb = [0xa3, 0xb1, 0xb1];
/// Actif, ou simple aperçu.
pub const VISEUR: Rgb = [0xf5, 0xc5, 0x31];
/// Réellement vu par une application, jamais autre chose.
pub const DIRECT: Rgb = [0xff, 0x4a, 0x3d];
/// Texte posé sur le jaune ou le rouge.
pub const ENCRE: Rgb = [0x1b, 0x16, 0x00];

/// Remplit une page avec les couleurs, sous forme de variables CSS. `--fond-rvb` sert aux voiles transparents.
pub fn page(html: &str) -> String {
    let all = [("fond", FOND), ("plan", PLAN), ("leve", LEVE), ("haut", HAUT), ("fin", FIN), ("texte", TEXTE), ("doux", DOUX), ("viseur", VISEUR), ("direct", DIRECT), ("encre", ENCRE)];
    let css: String = all.iter().map(|(n, [r, g, b])| format!("--{n}:#{r:02x}{g:02x}{b:02x};")).collect();
    let [r, g, b] = FOND;
    html.replace("/*jetons*/", &format!("{css}--fond-rvb:{r} {g} {b};"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn page_en_couleurs() {
        let p = super::page(include_str!("../web/index.html"));
        assert!(p.contains(":root{--fond:#0e1416;") && p.contains("--fond-rvb:14 20 22;") && !p.contains("jetons"));
        // Toute variable employée doit exister.
        for v in p.split("var(--").skip(1).filter_map(|s| s.split([')', ',']).next()) { assert!(p.contains(&format!("--{v}:")), "--{v}") }
    }
}
