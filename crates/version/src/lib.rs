//! The version of both programs, with the number of the build: "0.8.0.17".

pub const VERSION: &str = env!("COMMANDER_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn four_numbers() {
        let parts: Vec<&str> = super::VERSION.split('.').collect();
        assert!(parts.len() == 4 && parts.iter().all(|p| p.parse::<u32>().is_ok()), "{}", super::VERSION);
    }
}
