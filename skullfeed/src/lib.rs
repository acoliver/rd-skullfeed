//! Stage-0 placeholder. The real reader lands with stage 1 of the delivery plan;
//! the crate exists so the workspace and the verification gates build today.

pub fn placeholder() -> &'static str {
    "skullfeed reader is not implemented yet"
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_states_not_implemented() {
        assert!(super::placeholder().contains("not implemented"));
    }
}
