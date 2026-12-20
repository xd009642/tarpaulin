pub fn increment(value: u32) -> u32 {
    value + 1
}

#[cfg(test)]
mod tests {
    #[test]
    fn passes() {
        assert_eq!(super::increment(3), 4);
    }

    #[test]
    fn it_works() {
        assert_eq!(2 + 2, 5);
    }
}
