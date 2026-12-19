pub fn is_leap_year(year: i32) -> bool {
    year % 4 == 0
}

#[cfg(test)]
mod tests {
    use super::is_leap_year;

    #[test]
    fn leap_years_are_divisible_by_four() {
        assert!(is_leap_year(2024));
        assert!(is_leap_year(1996));
    }

    #[test]
    fn century_years_are_not_leap() {
        assert!(!is_leap_year(1900));
        assert!(!is_leap_year(2100));
    }

    #[test]
    fn four_hundred_years_are_leap() {
        assert!(is_leap_year(2000));
        assert!(is_leap_year(2400));
    }

    #[test]
    fn ordinary_years_are_not_leap() {
        assert!(!is_leap_year(2023));
        assert!(!is_leap_year(1999));
    }
}
