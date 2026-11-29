use super::*;
use crate::host::{AddressMode, ProjectedBlend, ProjectedTriangle};
use objc2_metal::{MTLRenderPipelineColorAttachmentDescriptor, MTLSamplerMipFilter};

#[repr(C)]
struct Vertex {
    clip: [f32; 4],
    rgba: [f32; 4],
    uv: [f32; 2],
    padding: [f32; 2],
    affine_origin: [f32; 4],
    affine_gradient: [f32; 4],
}

impl MetalBackend {
    pub(super) fn encode_projected(
        &mut self,
        triangles: &[ProjectedTriangle],
        presentation: bool,
    ) -> Result<(), String> {
        let frame = self
            .active_frame
            .as_ref()
            .ok_or("no active projected frame")?;
        let target = frame.target.clone();
        let command = frame.command_buffer.clone();
        if presentation && !self.pending_mips.is_empty() {
            let blit = command
                .blitCommandEncoder()
                .ok_or("cannot generate mipmaps")?;
            for id in self.pending_mips.drain() {
                if let Some(texture) = self.textures.get(&id) {
                    if texture.raw.mipmapLevelCount() > 1 {
                        blit.generateMipmapsForTexture(&texture.raw);
                    }
                }
            }
            blit.endEncoding();
        }
        let pass = render_pass(&target, MTLLoadAction::Clear, [0.; 4]);
        let encoder = command
            .renderCommandEncoderWithDescriptor(&pass)
            .ok_or("cannot open projected render pass")?;
        let stage = if presentation {
            self.scene_size
        } else {
            target.extent
        };
        let logical_pixel = [
            stage.width as f32 / target.extent.width as f32,
            stage.height as f32 / target.extent.height as f32,
        ];
        unsafe {
            encoder.setFragmentBytes_length_atIndex(
                NonNull::from(&logical_pixel).cast(),
                size_of_val(&logical_pixel),
                0,
            );
        }
        let result = (|| {
            for triangle in triangles {
                let Some(scissor) = metal_scissor(triangle.clip, stage, target.extent) else {
                    continue;
                };
                let Some(vertices) = projected_vertices(triangle, stage) else {
                    continue;
                };
                let pipeline = self.pipeline(PipelineKey {
                    shader: ShaderKind::Projected,
                    blend: PipelineBlend::Projected(triangle.blend),
                    stencil: StencilMode::Disabled,
                    color_format: target.format,
                })?;
                let texture = self
                    .textures
                    .get(&triangle.texture)
                    .map_or_else(|| self.white_texture.clone(), |texture| texture.raw.clone());
                let mipmapped = presentation && triangle.linear && texture.mipmapLevelCount() > 1;
                let sampler =
                    self.projected_sampler(triangle.linear, mipmapped, triangle.address)?;
                encoder.setRenderPipelineState(&pipeline);
                encoder.setScissorRect(scissor);
                unsafe {
                    encoder.setFragmentSamplerState_atIndex(Some(&sampler), 0);
                    encoder.setFragmentTexture_atIndex(Some(&texture), 0);
                    encoder.setVertexBytes_length_atIndex(
                        NonNull::from(&vertices).cast(),
                        size_of_val(&vertices),
                        0,
                    );
                    encoder.drawPrimitives_vertexStart_vertexCount(
                        MTLPrimitiveType::Triangle,
                        0,
                        3,
                    );
                }
            }
            Ok(())
        })();
        encoder.endEncoding();
        result
    }

    fn projected_sampler(
        &mut self,
        linear: bool,
        mipmapped: bool,
        address: [AddressMode; 2],
    ) -> Result<Retained<ProtocolObject<dyn MTLSamplerState>>, String> {
        let key = (linear, mipmapped, address);
        if let Some(sampler) = self.projected_samplers.get(&key) {
            return Ok(sampler.clone());
        }
        let desc = MTLSamplerDescriptor::new();
        let filter = if linear {
            MTLSamplerMinMagFilter::Linear
        } else {
            MTLSamplerMinMagFilter::Nearest
        };
        desc.setMinFilter(filter);
        desc.setMagFilter(filter);
        if mipmapped {
            desc.setMipFilter(MTLSamplerMipFilter::Linear);
            desc.setMaxAnisotropy(4);
        }
        let address = address.map(|mode| match mode {
            AddressMode::Mirror => MTLSamplerAddressMode::MirrorRepeat,
            AddressMode::Repeat => MTLSamplerAddressMode::Repeat,
        });
        desc.setSAddressMode(address[0]);
        desc.setTAddressMode(address[1]);
        let sampler = self
            .device
            .newSamplerStateWithDescriptor(&desc)
            .ok_or("cannot create projected sampler")?;
        self.projected_samplers.insert(key, sampler.clone());
        Ok(sampler)
    }
}

fn projected_vertices(triangle: &ProjectedTriangle, stage: Extent2D) -> Option<[Vertex; 3]> {
    let textured = triangle.texture != TextureId(0);
    let perspective = textured
        || triangle
            .vertices
            .iter()
            .any(|v| v.argb != triangle.vertices[0].argb || v.reciprocal_w < 0.);
    if triangle.vertices.iter().any(|v| {
        !v.position[0].is_finite()
            || !v.position[1].is_finite()
            || (perspective && !v.reciprocal_w.is_finite())
            || (textured && v.uv.iter().any(|x| !x.is_finite()))
    }) {
        return None;
    }
    let rhw = triangle.vertices.map(|v| {
        if v.reciprocal_w == 0. {
            1.
        } else {
            v.reciprocal_w
        }
    });
    let (origin, gradient) = affine_uv(
        triangle,
        textured && !triangle.linear && rhw[0] > 0. && rhw[1] == rhw[0] && rhw[2] == rhw[0],
    );
    Some(std::array::from_fn(|i| {
        let v = triangle.vertices[i];
        let [x, y, z] = v.position;
        let w = if perspective { rhw[i].recip() } else { 1. };
        // Translate integer D3D pixel centers to half-integer GPU pixel centers.
        Vertex {
            clip: [
                ((x + 0.5) * 2. / stage.width as f32 - 1.) * w,
                (1. - (y + 0.5) * 2. / stage.height as f32) * w,
                if z.is_finite() { z * w } else { 0. },
                w,
            ],
            rgba: [16, 8, 0, 24].map(|shift| ((v.argb >> shift) & 255u32) as f32 / 255.),
            uv: if textured { v.uv } else { [0.; 2] },
            padding: [0.; 2],
            affine_origin: origin,
            affine_gradient: gradient,
        }
    }))
}

fn affine_uv(triangle: &ProjectedTriangle, enabled: bool) -> ([f32; 4], [f32; 4]) {
    if !enabled {
        return ([0.; 4], [0.; 4]);
    }
    let [[ax, ay], [bx, by], [cx, cy]] = triangle.vertices.map(|v| {
        [v.position[0], v.position[1]].map(|v| (f64::from(v) * 256. + 0.5).floor() / 256.)
    });
    let denominator = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if denominator == 0. {
        return ([0.; 4], [0.; 4]);
    }
    let mut origin = [0., 0., 1., 0.];
    let mut gradient = [0.; 4];
    // Point sampling at a texel boundary must use the original pixel center.
    for i in 0..2 {
        let [a, b, c] = triangle.vertices.map(|v| f64::from(v.uv[i]));
        let dx = ((b - a) * (cy - ay) - (c - a) * (by - ay)) / denominator;
        let dy = ((c - a) * (bx - ax) - (b - a) * (cx - ax)) / denominator;
        origin[i] = (a - dx * ax - dy * ay) as f32;
        gradient[i] = dx as f32;
        gradient[i + 2] = dy as f32;
    }
    (origin, gradient)
}

pub(super) fn apply_blend(
    attachment: &MTLRenderPipelineColorAttachmentDescriptor,
    mode: ProjectedBlend,
) {
    use MTLBlendFactor as F;
    let (src, dst) = match mode {
        ProjectedBlend::Alpha => (F::SourceAlpha, F::OneMinusSourceAlpha),
        ProjectedBlend::Add => (F::SourceAlpha, F::One),
        ProjectedBlend::Premultiplied => (F::One, F::OneMinusSourceAlpha),
        ProjectedBlend::Multiply => (F::Zero, F::SourceColor),
        ProjectedBlend::Invert => (F::OneMinusDestinationColor, F::Zero),
        ProjectedBlend::ModulateAdd => (F::DestinationColor, F::One),
    };
    let alpha = |factor| match factor {
        F::SourceColor => F::SourceAlpha,
        F::DestinationColor => F::DestinationAlpha,
        F::OneMinusDestinationColor => F::OneMinusDestinationAlpha,
        factor => factor,
    };
    attachment.setSourceRGBBlendFactor(src);
    attachment.setDestinationRGBBlendFactor(dst);
    attachment.setSourceAlphaBlendFactor(alpha(src));
    attachment.setDestinationAlphaBlendFactor(alpha(dst));
}
