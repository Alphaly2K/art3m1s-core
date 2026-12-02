#include <metal_stdlib>
using namespace metal;

struct VertexInput {
    float2 position;
    float2 uv;
};

struct VertexUniforms {
    float4x4 transform;
    float2 size;
    float2 uv_offset;
    float2 uv_scale;
    float2 padding;
};

struct RasterData {
    float4 position [[position]];
    float2 uv [[user(locn0)]];
    float2 model_position [[user(locn1)]];
};

struct SpriteUniforms {
    float4 opacity_flags; // opacity, grayscale, negative, emote enabled
    float4 multiply;
    float4 emote_uv_rect;
    float4 emote_color_tl;
    float4 emote_color_tr;
    float4 emote_color_bl;
    float4 emote_color_br;
    float4 emote_blend_mode;
    float4 emote_clip_rect;
    float4 emote_wipe;
    float4 sample_rect;
    float4 sprite_effect; // mosaic block size, effect mode, parameter, soft rule
    float4 copy_source;
    float4 copy_destination;
};

struct EffectUniforms {
    float4 alpha_progress_vague_opaque;
    float4 color_multiply_grayscale;
    float4 negative_padding;
};

vertex RasterData sprite_vertex(
    uint vertex_id [[vertex_id]],
    constant VertexInput *vertices [[buffer(0)]],
    constant VertexUniforms &uniforms [[buffer(1)]]) {
    VertexInput input = vertices[vertex_id];
    RasterData out;
    float2 local = input.position * uniforms.size;
    out.position = uniforms.transform * float4(local, 0.0, 1.0);
    out.uv = uniforms.uv_offset + input.uv * uniforms.uv_scale;
    out.model_position = input.position;
    return out;
}

uint2 texel_at_uv(float2 uv, uint2 size) {
    return min(uint2(clamp(uv, 0.0, 1.0) * float2(size)), size - uint2(1));
}

fragment float4 sprite_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    texture2d<float> rule_mask [[texture(1)]],
    sampler linear_sampler [[sampler(0)]],
    constant SpriteUniforms &uniforms [[buffer(0)]]) {
    float4 rect = uniforms.sample_rect;
    float4 color;
    if (uniforms.sprite_effect.y == 3.0) {
        float4 destination = uniforms.copy_destination;
        float4 area = uniforms.copy_source;
        if (any(destination.zw == 0.0) || any(area.zw == 0.0)) {
            discard_fragment();
        }
        float2 relative = floor(in.position.xy) - destination.xy;
        float2 texel = area.xy + trunc(relative * area.zw / destination.zw);
        float2 size = float2(source.get_width(), source.get_height());
        if (any(texel < 0.0) || any(texel >= size)) {
            return float4(0.0, 0.0, 0.0, 1.0);
        }
        return float4(source.read(uint2(texel)).rgb, 1.0);
    } else if (uniforms.sprite_effect.x > 0.0) {
        uint2 size = uint2(source.get_width(), source.get_height());
        uint block = uint(min(uniforms.sprite_effect.x, float(max(size.x, size.y))));
        uint2 origin = texel_at_uv(in.uv, size) / block * block;
        color = source.read(origin);
    } else if (all(rect.zw > rect.xy)) {
        float2 size = float2(source.get_width(), source.get_height());
        float2 dx = dfdx(in.uv);
        float2 dy = dfdy(in.uv);
        // Keep each bilinear tap inside the sprite's atlas cell.
        float2 inset = min(0.5 / size, (rect.zw - rect.xy) * 0.5);
        float2 lo = rect.xy + inset;
        float2 hi = max(lo, rect.zw - inset);
        int nx = int(clamp(ceil(length(dx * size) - 0.001), 1.0, 4.0));
        int ny = int(clamp(ceil(length(dy * size) - 0.001), 1.0, 4.0));
        color = float4(0.0);
        for (int y = 0; y < ny; ++y) {
            for (int x = 0; x < nx; ++x) {
                float2 uv = in.uv + dx * ((float(x) + 0.5) / float(nx) - 0.5)
                                  + dy * ((float(y) + 0.5) / float(ny) - 0.5);
                color += source.sample(linear_sampler, clamp(uv, lo, hi), level(0.0));
            }
        }
        color /= float(nx * ny);
    } else {
        color = source.sample(linear_sampler, in.uv);
    }
    if (uniforms.opacity_flags.w != 0.0) {
        float4 clip = uniforms.emote_clip_rect;
        if (in.model_position.x < clip.x || in.model_position.y < clip.y ||
            in.model_position.x > clip.z || in.model_position.y > clip.w) {
            discard_fragment();
        }
        float2 uv_span = uniforms.emote_uv_rect.zw - uniforms.emote_uv_rect.xy;
        float2 divisor = float2(
            abs(uv_span.x) > 0.000001 ? uv_span.x : 1.0,
            abs(uv_span.y) > 0.000001 ? uv_span.y : 1.0);
        float2 local_uv = clamp(
            (in.uv - uniforms.emote_uv_rect.xy) / divisor,
            float2(0.0), float2(1.0));
        float4 top = mix(uniforms.emote_color_tl, uniforms.emote_color_tr, local_uv.x);
        float4 bottom = mix(uniforms.emote_color_bl, uniforms.emote_color_br, local_uv.x);
        color *= mix(top, bottom, local_uv.y);
        if (uniforms.emote_wipe.z > 0.5) {
            color.a = clamp(
                color.a * uniforms.emote_wipe.x + uniforms.emote_wipe.y,
                0.0, 1.0);
        }
        uint blend_mode = uint(uniforms.emote_blend_mode.x);
        if ((blend_mode & 0xF0) == 0x10) {
            color.rgb = clamp(color.rgb * 2.0, float3(0.0), float3(1.0));
        }
        uint native_mode = blend_mode & 0x0F;
        if (native_mode == 3 || native_mode == 4) {
            color.rgb *= color.a;
        } else if (native_mode == 5) {
            color.rgb = float3(1.0) - color.rgb;
        }
        if (color.a <= 0.003) {
            discard_fragment();
        }
    }
    if (uniforms.sprite_effect.y == 2.0) {
        float3 rgb = round(color.rgb * 255.0);
        if (uniforms.sprite_effect.z != 0.0) {
            rgb = 255.0 - rgb;
        }
        float luma = floor(dot(rgb, float3(85.0, 86.0, 85.0)) / 256.0);
        color.rgb = floor(round(uniforms.multiply.xyz * 255.0) * luma / 256.0) / 255.0;
    } else {
        color.rgb *= uniforms.multiply.xyz;
        if (uniforms.opacity_flags.y != 0.0) {
            float gray = dot(color.rgb, float3(0.299, 0.587, 0.114));
            color.rgb = float3(gray);
        }
    }
    if (uniforms.opacity_flags.z != 0.0) {
        color.rgb = float3(1.0) - color.rgb;
    }
    if (uniforms.sprite_effect.y == 1.0) {
        uint2 size = uint2(rule_mask.get_width(), rule_mask.get_height());
        float rule = rule_mask.read(texel_at_uv(in.uv, size)).r;
        float progress = uniforms.sprite_effect.z;
        float coverage = uniforms.sprite_effect.w > 0.5
            ? clamp(progress * 2.0 - rule, 0.0, 1.0)
            : float(progress * 256.0 > rule * 255.0);
        color.a *= coverage;
    }
    color.a *= uniforms.opacity_flags.x;
    return color;
}

struct OldMovieUniforms {
    float4 film; // blur offset x/y, grain level, glow
    float4 seed; // low/high 16-bit halves of the grain seed
    float4 scratches[4]; // top x, bottom x, signed intensity
};

uint old_movie_hash(uint value) {
    value = (value ^ (value >> 16)) * 0x7feb352du;
    value = (value ^ (value >> 15)) * 0x846ca68bu;
    return value ^ (value >> 16);
}

fragment float4 old_movie_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    constant OldMovieUniforms &uniforms [[buffer(0)]]) {
    uint2 size = uint2(source.get_width(), source.get_height());
    uint2 pixel = texel_at_uv(in.uv, size);
    int2 neighbor = clamp(int2(pixel) + int2(clamp(uniforms.film.xy, -3.0, 3.0)),
        int2(0), int2(size - uint2(1)));
    float3 rgb = round(source.read(pixel).rgb * 255.0);
    float3 sample = round(source.read(uint2(neighbor)).rgb * 255.0);
    rgb = floor((rgb + sample) / 2.0);
    uint seed = uint(clamp(uniforms.seed.x, 0.0, 65535.0))
        | (uint(clamp(uniforms.seed.y, 0.0, 65535.0)) << 16);
    uint grain_key = seed ^ (pixel.x * 0x9e3779b9u) ^ (pixel.y * 0x85ebca6bu);
    uint noise = uint(clamp(uniforms.film.z, 0.0, 24.0));
    float grain = float(old_movie_hash(grain_key) % (noise + 1u));
    rgb = clamp(rgb + clamp(uniforms.film.w, 0.0, 24.0) - grain, 0.0, 255.0);
    uint lines = max(size.y - 1u, 1u);
    for (uint index = 0; index < 4u; ++index) {
        float3 scratch = uniforms.scratches[index].xyz;
        uint2 ends = uint2(clamp(scratch.xy, 0.0, float(size.x - 1u)));
        uint x = (ends.x * (lines - pixel.y) + ends.y * pixel.y + lines / 2u) / lines;
        if (pixel.x == x) {
            rgb = clamp(rgb + scratch.z, 0.0, 255.0);
        }
    }
    return float4(rgb / 255.0, 1.0);
}

// Smooth oblique edges without softening already aligned horizontal and vertical lines.
fragment float4 present_antialias_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    sampler linear_sampler [[sampler(0)]]) {
    float2 texel = 1.0 / float2(float(source.get_width()), float(source.get_height()));
    const float4 luma = float4(0.299, 0.587, 0.114, 0.25);
    float4 center = source.sample(linear_sampler, in.uv);
    float2 dx = float2(texel.x, 0.0);
    float2 dy = float2(0.0, texel.y);
    float2 gradient = float2(
        dot(source.sample(linear_sampler, in.uv + dx) - source.sample(linear_sampler, in.uv - dx), luma),
        dot(source.sample(linear_sampler, in.uv + dy) - source.sample(linear_sampler, in.uv - dy), luma));
    float major = max(abs(gradient.x), abs(gradient.y));
    float minor = min(abs(gradient.x), abs(gradient.y));
    if (major < 0.08 || minor < major * 0.2) {
        return center;
    }
    float2 offset = gradient * texel * (0.5 / major);
    float4 sides = source.sample(linear_sampler, in.uv + offset, level(0.0))
                 + source.sample(linear_sampler, in.uv - offset, level(0.0));
    return center * 0.5 + sides * 0.25;
}

fragment float4 unpremultiply_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    sampler linear_sampler [[sampler(0)]]) {
    float4 color = source.sample(linear_sampler, in.uv);
    return float4(color.a > 0.0 ? clamp(color.rgb / color.a, 0.0, 1.0) : float3(0.0), color.a);
}

fragment float4 alpha_mask_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    texture2d<float> mask [[texture(1)]],
    sampler linear_sampler [[sampler(0)]],
    constant EffectUniforms &uniforms [[buffer(1)]]) {
    float4 color = source.sample(linear_sampler, in.uv);
    float coverage = mask.sample(linear_sampler, in.uv).a;
    float mask_alpha = uniforms.alpha_progress_vague_opaque.x *
        mix(coverage, 1.0 - coverage, uniforms.negative_padding.y);
    color.rgb *= uniforms.color_multiply_grayscale.xyz * mask_alpha;
    color.a *= mask_alpha;
    return color;
}

fragment float4 group_composite_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    texture2d<float> mask [[texture(1)]],
    sampler linear_sampler [[sampler(0)]],
    constant EffectUniforms &uniforms [[buffer(1)]]) {
    float4 color = source.sample(linear_sampler, in.uv);
    float source_alpha = color.a;
    float3 rgb = source_alpha > 0.0 ? color.rgb / source_alpha : float3(0.0);
    rgb *= uniforms.color_multiply_grayscale.xyz;
    if (uniforms.color_multiply_grayscale.w != 0.0) {
        float gray = dot(rgb, float3(0.299, 0.587, 0.114));
        rgb = float3(gray);
    }
    if (uniforms.negative_padding.x != 0.0) {
        rgb = float3(1.0) - rgb;
    }
    float mask_alpha = mask.sample(linear_sampler, in.uv).a;
    float output_alpha = mix(
        source_alpha,
        1.0,
        uniforms.alpha_progress_vague_opaque.w) *
        uniforms.alpha_progress_vague_opaque.x * mask_alpha;
    return float4(rgb * output_alpha, output_alpha);
}

fragment float4 rule_transition_fragment(
    RasterData in [[stage_in]],
    texture2d<float> source [[texture(0)]],
    texture2d<float> mask [[texture(1)]],
    sampler linear_sampler [[sampler(0)]],
    constant EffectUniforms &uniforms [[buffer(1)]]) {
    float4 color = source.sample(linear_sampler, in.uv);
    float rule = mask.sample(linear_sampler, in.uv).r;
    float progress = uniforms.alpha_progress_vague_opaque.y;
    float vague = max(uniforms.alpha_progress_vague_opaque.z, 1.0 / 255.0);
    float threshold = progress * (1.0 + vague) - vague;
    float keep = smoothstep(threshold, threshold + vague, rule);
    color.rgb *= uniforms.color_multiply_grayscale.xyz;
    color.a *= uniforms.alpha_progress_vague_opaque.x * keep;
    return color;
}


vertex RasterData fullscreen_vertex(uint vertex_id [[vertex_id]]) {
    float2 ndc[4] = {
        float2(-1.0, 1.0),
        float2(1.0, 1.0),
        float2(-1.0, -1.0),
        float2(1.0, -1.0)
    };
    float2 uv[4] = {
        float2(0.0, 0.0),
        float2(1.0, 0.0),
        float2(0.0, 1.0),
        float2(1.0, 1.0)
    };
    RasterData out;
    out.position = float4(ndc[vertex_id], 0.0, 1.0);
    out.uv = uv[vertex_id];
    out.model_position = uv[vertex_id];
    return out;
}

fragment float4 yuv_convert_fragment(
    RasterData in [[stage_in]],
    texture2d<float> luma [[texture(0)]],
    texture2d<float> chroma [[texture(1)]],
    sampler linear_sampler [[sampler(0)]],
    constant float4 &params [[buffer(0)]]) {
    float y = luma.sample(linear_sampler, in.uv).r;
    float2 cbcr = chroma.sample(linear_sampler, in.uv).rg;
    if (params.x > 0.5) {
        y = (y - 16.0 / 255.0) * (255.0 / 219.0);
        cbcr = (cbcr - 16.0 / 255.0) * (255.0 / 224.0);
    }
    float cb = cbcr.x - 0.5;
    float cr = cbcr.y - 0.5;
    float r = y + 1.5748 * cr;
    float g = y - 0.1873 * cb - 0.4681 * cr;
    float b = y + 1.8556 * cb;
    return float4(clamp(float3(r, g, b), 0.0, 1.0), 1.0);
}

fragment float4 yuv420p_convert_fragment(
    RasterData in [[stage_in]],
    texture2d<float> luma [[texture(0)]],
    texture2d<float> chroma_u [[texture(1)]],
    texture2d<float> chroma_v [[texture(2)]],
    sampler linear_sampler [[sampler(0)]]) {
    float y = (luma.sample(linear_sampler, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
    float u = chroma_u.sample(linear_sampler, in.uv).r - 0.5;
    float v = chroma_v.sample(linear_sampler, in.uv).r - 0.5;
    float r = y + 1.5748 * v;
    float g = y - 0.1873 * u - 0.4681 * v;
    float b = y + 1.8556 * u;
    return float4(clamp(float3(r, g, b), 0.0, 1.0), 1.0);
}

struct ProjectedInput {
    float4 clip;
    float4 rgba;
    float2 uv;
    float2 padding;
    float4 affine_origin;
    float4 affine_gradient;
};

struct ProjectedOutput {
    float4 position [[position]];
    float4 rgba;
    float2 uv;
    float4 affine_origin [[flat]];
    float4 affine_gradient [[flat]];
};

vertex ProjectedOutput projected_vertex(constant ProjectedInput *vertices [[buffer(0)]],
                                        uint index [[vertex_id]]) {
    ProjectedInput input = vertices[index];
    return {input.clip, input.rgba, input.uv, input.affine_origin, input.affine_gradient};
}

fragment float4 projected_fragment(ProjectedOutput input [[stage_in]],
                                    texture2d<float> image [[texture(0)]],
                                    sampler filter [[sampler(0)]],
                                    constant float2 &logical_pixel [[buffer(0)]]) {
    float2 uv = input.uv;
    if (input.affine_origin.z != 0.0) {
        float2 pixel = input.position.xy * logical_pixel - 0.5;
        uv = input.affine_origin.xy + input.affine_gradient.xy * pixel.x
            + input.affine_gradient.zw * pixel.y;
    }
    float4 color = input.rgba * image.sample(filter, uv);
    if (color.a <= 0.0) discard_fragment();
    return color;
}
