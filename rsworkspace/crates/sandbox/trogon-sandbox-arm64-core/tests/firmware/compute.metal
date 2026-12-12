#include <metal_stdlib>
using namespace metal;
kernel void add_bias(device const uint *input [[buffer(0)]], device uint *output [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    output[i] = input[i] + 7u;
}
kernel void add_scaled(device const uint *input [[buffer(1)]], device uint *output [[buffer(2)]], uint i [[thread_position_in_grid]]) {
    output[i] = input[i] * 3u + 8u;
}

kernel void multiply_matrices(device const float *left [[buffer(0)]],
                              device const float *right [[buffer(1)]],
                              device float *result [[buffer(2)]],
                              uint2 position [[thread_position_in_grid]]) {
    float total = 0;
    for (uint k = 0; k < 64; ++k) {
        total += left[64 * position.y + k] * right[64 * k + position.x];
    }
    result[64 * position.y + position.x] = total;
}

kernel void multiply_matrices_tiled(device const float *left [[buffer(0)]],
                                    device const float *right [[buffer(1)]],
                                    device float *result [[buffer(2)]],
                                    uint2 group [[threadgroup_position_in_grid]],
                                    uint2 lane [[thread_position_in_threadgroup]]) {
    threadgroup float left_tile[16][16];
    threadgroup float right_tile[16][16];
    uint row = group.y * 16 + lane.y;
    uint column = group.x * 16 + lane.x;
    float total = 0;
    for (uint tile = 0; tile < 64; tile += 16) {
        left_tile[lane.y][lane.x] = left[row * 64 + tile + lane.x];
        right_tile[lane.y][lane.x] = right[(tile + lane.y) * 64 + column];
        threadgroup_barrier(mem_flags::mem_threadgroup);
        for (uint k = 0; k < 16; ++k) {
            total += left_tile[lane.y][k] * right_tile[k][lane.x];
        }
        threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    result[row * 64 + column] = total;
}
