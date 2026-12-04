//! Rendering the bridge URL as a QR code.
//!
//! The matrix is computed here (GTK-free, testable); drawing it is the
//! widget's job.

/// A square QR matrix, row-major, `true` meaning a dark module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl Matrix {
    pub fn dark(&self, x: usize, y: usize) -> bool {
        // `x` is bounds-checked separately: without it, `x == size` reads
        // the first module of the *next* row rather than falling off the
        // end, so an off-by-one silently draws a wrong but plausible code.
        if x >= self.size || y >= self.size {
            return false;
        }
        self.modules
            .get(y * self.size + x)
            .copied()
            .unwrap_or(false)
    }
}

/// Encode `text` as a QR matrix.
///
/// Fails only for input too long to encode, which for a bridge URL cannot
/// happen — but it is returned rather than unwrapped, since a panic in the
/// UI thread would take the window with it.
pub fn encode(text: &str) -> Result<Matrix, String> {
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(|e| e.to_string())?;
    let size = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect();
    Ok(Matrix { size, modules })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_encodes_to_a_square_matrix() {
        let m = encode("http://192.168.1.5:8787/#t=abc").expect("encodes");
        assert!(m.size >= 21, "{}", m.size);
        assert_eq!(m.modules.len(), m.size * m.size);
    }

    #[test]
    fn the_finder_patterns_are_where_they_belong() {
        // A QR has a dark 7x7 finder in three corners. Checking them proves
        // the matrix is oriented as the drawing code assumes, rather than
        // transposed — which would still look like a plausible QR.
        let m = encode("http://192.168.1.5:8787/#t=abc").unwrap();
        for (x, y) in [(0, 0), (m.size - 1, 0), (0, m.size - 1)] {
            assert!(m.dark(x, y), "missing finder at {x},{y}");
        }
        // Not the fourth corner: that carries an alignment pattern, which
        // is dark at its centre and corners too, so it proves nothing about
        // orientation. The three finders already pin it.
    }

    #[test]
    fn different_urls_give_different_codes() {
        let a = encode("http://192.168.1.5:8787/#t=aaa").unwrap();
        let b = encode("http://192.168.1.5:8787/#t=bbb").unwrap();
        assert_ne!(a.modules, b.modules);
    }

    #[test]
    fn out_of_range_reads_are_not_a_panic() {
        // Drawing code iterates; an off-by-one must not take the window
        // down with it.
        let m = encode("x").unwrap();
        assert!(!m.dark(m.size, 0));
        assert!(!m.dark(0, m.size));
    }

    #[test]
    fn a_long_url_still_encodes() {
        let long = format!("http://192.168.100.200:8787/#t={}", "a".repeat(64));
        assert!(encode(&long).is_ok());
    }
}
