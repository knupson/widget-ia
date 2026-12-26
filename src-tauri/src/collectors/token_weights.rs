/// Índice comparativo; no representa cuota ni precio.
pub struct TokenWeights {
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}
pub const TOKEN_WEIGHTS: TokenWeights = TokenWeights {
    cache_read: 0.1,
    cache_write: 2.,
    output: 5.,
};
pub fn effective(input: f64, read: f64, write: f64, output: f64) -> f64 {
    (input
        + read * TOKEN_WEIGHTS.cache_read
        + write * TOKEN_WEIGHTS.cache_write
        + output * TOKEN_WEIGHTS.output
        + 0.5)
        .floor()
}
