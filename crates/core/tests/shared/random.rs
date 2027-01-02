//! The random numbers of all tests.

/// The splitmix64 generator, so that the same seed always makes the same choices.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: u16) -> usize {
        let [first, second, ..] = self.number().to_le_bytes();
        usize::from(u16::from_le_bytes([first, second]) % limit)
    }

    pub fn number(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }
}
