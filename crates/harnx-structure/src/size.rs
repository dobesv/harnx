//! Compact byte sizes for outline rows.

/// Format a byte count the way outline rows show it: `812 B`, `56.1 KiB`, `4.0 MiB`.
pub fn human_size(bytes: usize) -> String {
    const KIB_BYTES: usize = 1024;
    const KIB: f64 = KIB_BYTES as f64;
    if bytes < KIB_BYTES {
        return format!("{bytes} B");
    }
    let kib = bytes as f64 / KIB;
    if kib < KIB {
        return format!("{kib:.1} KiB");
    }
    format!("{:.1} MiB", kib / KIB)
}

#[cfg(test)]
mod tests {
    use super::human_size;

    #[test]
    fn sizes_use_binary_units_with_one_decimal() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(57_446), "56.1 KiB");
        assert_eq!(human_size(4 * 1024 * 1024), "4.0 MiB");
    }
}
