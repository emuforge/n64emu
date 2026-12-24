// Noise. How the hardware makes it is not known. The mixing step is the finalizer of MurmurHash3, which is in the public domain.

uint noiseMix(uint v) {
    v ^= v >> 16;
    v *= 0x85EBCA6Bu;
    v ^= v >> 13;
    v *= 0xC2B2AE35u;
    return v ^ (v >> 16);
}

uint noiseSeed(uint a, uint b, uint c) { return noiseMix(a + 0x9E3779B9u * noiseMix(b + 0x9E3779B9u * noiseMix(c))); }

// From 0 up to, but without, 1.
float noiseNext(inout uint seed) {
    seed = noiseMix(seed + 0x9E3779B9u);
    return float(seed >> 8) / 16777216.0;
}
