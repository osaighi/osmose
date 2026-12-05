//! Codes QR rendus en image RGBA (affichés dans Slint).

use qrcode::{Color, EcLevel, QrCode};

/// Image RGBA (8 bits par canal, lignes contiguës).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Marge blanche autour du code (en modules ; 4 selon la norme).
pub const QUIET_ZONE: usize = 4;

/// Rend `data` en code QR : `scale` pixels par module, marge réglementaire incluse.
/// Renvoie `None` si les données sont trop longues pour un code QR.
pub fn render(data: &str, scale: usize) -> Option<Rgba> {
    let scale = scale.clamp(1, 16);
    let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M)
        .or_else(|_| QrCode::with_error_correction_level(data.as_bytes(), EcLevel::L))
        .ok()?;
    let modules = code.width();
    let colors = code.to_colors();
    let side = (modules + 2 * QUIET_ZONE) * scale;
    let mut pixels = vec![255u8; side * side * 4];
    for my in 0..modules {
        for mx in 0..modules {
            if colors[my * modules + mx] != Color::Dark {
                continue;
            }
            for dy in 0..scale {
                let y = (my + QUIET_ZONE) * scale + dy;
                let row = y * side * 4;
                for dx in 0..scale {
                    let x = (mx + QUIET_ZONE) * scale + dx;
                    let i = row + x * 4;
                    pixels[i..i + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
    }
    Some(Rgba { width: side as u32, height: side as u32, pixels })
}

/// Échelle adaptée pour viser environ `target_px` pixels de côté.
pub fn scale_for(data: &str, target_px: usize) -> usize {
    match QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M) {
        Ok(c) => (target_px / (c.width() + 2 * QUIET_ZONE)).clamp(2, 8),
        Err(_) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &Rgba, x: usize, y: usize) -> [u8; 4] {
        let i = (y * img.width as usize + x) * 4;
        img.pixels[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn renders_with_quiet_zone_and_finder_pattern() {
        let img = render("https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client", 3).unwrap();
        assert_eq!(img.width, img.height);
        assert_eq!(img.pixels.len(), (img.width * img.height * 4) as usize);
        assert_eq!(img.width as usize % 3, 0);
        // Marge blanche, puis motif de repérage noir en haut à gauche.
        assert_eq!(px(&img, 0, 0), [255, 255, 255, 255]);
        assert_eq!(px(&img, QUIET_ZONE * 3 - 1, QUIET_ZONE * 3 - 1), [255, 255, 255, 255]);
        assert_eq!(px(&img, QUIET_ZONE * 3, QUIET_ZONE * 3), [0, 0, 0, 255]);
        // Le module central du motif de repérage (3,3) est noir, (1,1) blanc.
        assert_eq!(px(&img, (QUIET_ZONE + 3) * 3 + 1, (QUIET_ZONE + 3) * 3 + 1), [0, 0, 0, 255]);
        assert_eq!(px(&img, (QUIET_ZONE + 1) * 3 + 1, (QUIET_ZONE + 1) * 3 + 1), [255, 255, 255, 255]);
    }

    #[test]
    fn long_wireguard_config_fits() {
        let conf = format!(
            "[Interface]\nPrivateKey = {}\nAddress = 10.77.0.2/32\nDNS = 10.77.0.1\n\n[Peer]\nPublicKey = {}\nEndpoint = 203.0.113.10:51820\nAllowedIPs = 10.77.0.0/24\nPersistentKeepalive = 25\n",
            "A".repeat(44),
            "B".repeat(44)
        );
        let s = scale_for(&conf, 300);
        let img = render(&conf, s).unwrap();
        assert!(img.width >= 150 && img.width <= 600, "{}", img.width);
        assert!(render(&"x".repeat(5000), 2).is_none(), "trop long pour un QR");
    }
}
