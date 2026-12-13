// The video's picture: the decoder's NV12 surface drawn into the window, scaled and
// converted to RGB in one draw (src/bin/siege-music-video.rs, `Shade`). Replaces the
// D3D11 video processor, whose every call costs the CPU several times a draw's.
// Built with: fxc /T vs_4_0 /E vs /O3 /Fo nv12_vs.cso nv12.hlsl
//             fxc /T ps_4_0 /E ps /O3 /Fo nv12_ps.cso nv12.hlsl

// x, y: the picture's share of the (padded) decoder surface
cbuffer Pic : register(b0) { float4 scale; };

struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

// one triangle over the viewport (the letterboxed picture's rectangle)
V vs(uint id : SV_VertexID) {
    float2 t = float2((id << 1) & 2, id & 2);
    V o;
    o.pos = float4(t * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = t * scale.xy;
    return o;
}

// the decoder's surfaces are arrays: each view is the frame's one slice
Texture2DArray<float> luma : register(t0);
Texture2DArray<float2> chroma : register(t1);
SamplerState lin : register(s0);

// BT.709, studio range (YouTube's H.264) to full-range RGB
float4 ps(V i) : SV_Target {
    float y = (luma.Sample(lin, float3(i.uv, 0)) - 16.0 / 255.0) * (255.0 / 219.0);
    float2 c = (chroma.Sample(lin, float3(i.uv, 0)) - 128.0 / 255.0) * (255.0 / 224.0);
    float3 rgb = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
    return float4(saturate(rgb), 1);
}
