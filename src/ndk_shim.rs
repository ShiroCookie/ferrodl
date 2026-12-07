//! Ersatz fuer `std::__ndk1::__hash_memory(const void*, size_t)`.
//!
//! Die vorkompilierte Skia aus skia-bindings wurde mit einem neueren NDK gebaut, dessen
//! libc++ diese Funktion enthaelt. Mit aelteren NDKs (z.B. r28) fehlt sie, und die App
//! stuerzt beim Laden der Bibliothek ab ("cannot locate symbol"). Skia nutzt sie nur fuer
//! interne Hash-Tabellen; jede gute, deterministische Hash-Funktion erfuellt den Zweck.
//! build.rs aktiviert diesen Ersatz nur, wenn das NDK das Symbol nicht selbst mitbringt.

/// 64-Bit-MurmurHash2 (wie libc++ fuer size_t = 64 Bit), Seed = Laenge.
#[no_mangle]
pub extern "C" fn _ZNSt6__ndk113__hash_memoryEPKvm(ptr: *const u8, len: usize) -> usize {
    if ptr.is_null() || len == 0 {
        return murmur2(&[]) as usize;
    }
    let data = unsafe { std::slice::from_raw_parts(ptr, len) };
    murmur2(data) as usize
}

fn murmur2(data: &[u8]) -> u64 {
    const M: u64 = 0xc6a4_a793_5bd1_e995;
    const R: u32 = 47;
    let mut h: u64 = (data.len() as u64).wrapping_mul(M);
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let mut k = u64::from_le_bytes(c.try_into().unwrap());
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h ^= k;
        h = h.wrapping_mul(M);
    }
    let rest = chunks.remainder();
    if !rest.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rest.len()].copy_from_slice(rest);
        h ^= u64::from_le_bytes(buf);
        h = h.wrapping_mul(M);
    }
    h ^= h >> R;
    h = h.wrapping_mul(M);
    h ^= h >> R;
    h
}
