// The auto exposure meter (exposure.rs): a 64-bin histogram of the HDR frame's
// luminance, in EV100. Each sample adds to the two bins around its EV100 in
// proportion to how close it is (a linear splat, as UE5's histogram does), so the
// mean of a flat image comes out at its own EV100, not at a bin centre.

// Must match `MeterParams` in exposure.rs.
struct Meter {
    // log2 of a pre-exposed luminance plus this is the pixel's EV100: the EV100 that
    // would show it as middle grey.
    ev_offset: f32,
    // The EV100 at the centre of bin 0.
    histogram_min: f32,
    // Bins per EV.
    bins_per_ev: f32,
    // Every `stride`-th pixel in x and y is metered.
    stride: u32,
}

const BINS: u32 = 64u;
// The weight of one sample, in fixed point, so the histogram can use integer atomics.
const WEIGHT_ONE: f32 = 256.0;

@group(0) @binding(0) var hdr: texture_2d<f32>;
@group(0) @binding(1) var<uniform> meter: Meter;
@group(0) @binding(2) var<storage, read_write> histogram: array<atomic<u32>, BINS>;

// Each workgroup fills its own histogram in fast shared memory first and adds it to
// the global one once, so the global atomics see 64 adds per workgroup, not one per
// sample.
var<workgroup> local_bins: array<atomic<u32>, BINS>;

@compute @workgroup_size(16, 16)
fn build_histogram(
    @builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) index: u32,
) {
    if index < BINS {
        atomicStore(&local_bins[index], 0u);
    }
    workgroupBarrier();

    let p = id.xy * meter.stride;
    if all(p < textureDimensions(hdr)) {
        let c = textureLoad(hdr, p, 0).rgb;
        let luminance = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
        // Black pixels land in bin 0, as anything darker than the histogram does.
        let ev = log2(max(luminance, 1e-20)) + meter.ev_offset;
        let x = clamp((ev - meter.histogram_min) * meter.bins_per_ev, 0.0, f32(BINS - 1u));
        let bin = min(u32(x), BINS - 2u);
        let upper = u32(round((x - f32(bin)) * WEIGHT_ONE));
        atomicAdd(&local_bins[bin], u32(WEIGHT_ONE) - upper);
        atomicAdd(&local_bins[bin + 1u], upper);
    }
    workgroupBarrier();

    if index < BINS {
        let count = atomicLoad(&local_bins[index]);
        if count > 0u {
            atomicAdd(&histogram[index], count);
        }
    }
}
