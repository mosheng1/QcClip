use super::*;
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_BOX};

struct Texture {
    texture: ID3D11Texture2D,
    input: ID3D11ShaderResourceView,
    output: Option<ID3D11RenderTargetView>,
}

impl Texture {
    fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: RENDER_TARGET_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        let mut input = None;
        let mut output = None;
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.context("无法创建模糊纹理")?;
            device.CreateShaderResourceView(&texture, None, Some(&mut input))?;
            device.CreateRenderTargetView(&texture, None, Some(&mut output))?;
            Ok(Self {
                texture,
                input: input.context("无法读取模糊纹理")?,
                output,
            })
        }
    }
}

struct Buffers {
    size: [u32; 3],
    source: Texture,
    horizontal: Texture,
    result: Texture,
    cached: Option<(gpui::ImageId, f32, u32, u32)>,
}

pub(super) struct Blur {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    params: ID3D11Buffer,
    background: Option<Buffers>,
    overlays: Vec<Option<Buffers>>,
    cursor: usize,
}

impl Blur {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        Ok(Self {
            vertex: create_vertex_shader(
                device,
                include_bytes!(concat!(env!("OUT_DIR"), "/blur_vs.cso")),
            )?,
            fragment: create_fragment_shader(
                device,
                include_bytes!(concat!(env!("OUT_DIR"), "/blur_ps.cso")),
            )?,
            params: create_constant_buffer::<[f32; 16]>(device)?
                .context("无法创建模糊参数缓冲区")?,
            background: None,
            overlays: Vec::new(),
            cursor: 0,
        })
    }

    pub(super) fn begin_frame(&mut self, surfaces: &[PaintSurface]) {
        let count = surfaces.iter().filter(|s| s.image_id.is_none()).count();
        if count == surfaces.len() {
            self.background = None;
        }
        self.cursor = 0;
        self.overlays.truncate(count);
    }

    pub(super) fn draw(
        &mut self,
        devices: &DirectXRendererDevices,
        globals: &DirectXGlobalElements,
        viewport: D3D11_VIEWPORT,
        target: &ID3D11Texture2D,
        output: &Option<ID3D11RenderTargetView>,
        depth: Option<&ID3D11DepthStencilView>,
        surface: &PaintSurface,
    ) -> Result<()> {
        let bounds = surface.bounds;
        let visible = bounds.intersect(&surface.content_mask.bounds);
        let x = visible.left().0.max(0.0);
        let y = visible.top().0.max(0.0);
        let right = visible.right().0.min(viewport.Width);
        let bottom = visible.bottom().0.min(viewport.Height);
        let radius = surface.blur_radius;
        if right <= x || bottom <= y || radius <= 0.0 || surface.opacity <= 0.0 {
            return Ok(());
        }
        let pad = if surface.image_id.is_some() {
            0.0
        } else {
            (3.0 * radius).ceil()
        };
        let region = D3D11_BOX {
            left: (x - pad) as u32,
            top: (y - pad) as u32,
            front: 0,
            right: (right + pad).ceil().min(viewport.Width) as u32,
            bottom: (bottom + pad).ceil().min(viewport.Height) as u32,
            back: 1,
        };
        let width = region.right - region.left;
        let height = region.bottom - region.top;
        let factor = if radius >= 24.0 {
            8
        } else if radius >= 8.0 {
            4
        } else if radius >= 3.0 {
            2
        } else {
            1
        };
        let w = width.div_ceil(factor);
        let h = height.div_ceil(factor);
        // 标签面板与工具栏可能同时显示，按绘制次序分别复用纹理。
        let slot = if surface.image_id.is_some() {
            &mut self.background
        } else {
            let index = self.cursor;
            self.cursor += 1;
            if index == self.overlays.len() {
                self.overlays.push(None);
            }
            &mut self.overlays[index]
        };
        let size = [width, height, factor];
        let device = &devices.device;
        if slot.as_ref().is_none_or(|b| b.size != size) {
            *slot = Some(Buffers {
                size,
                source: Texture::new(device, width, height)?,
                horizontal: Texture::new(device, w, h)?,
                result: Texture::new(device, w, h)?,
                cached: None,
            });
        }
        let buffers = slot.as_mut().unwrap();
        let key = surface
            .image_id
            .map(|id| (id, radius, region.left, region.top));
        let ctx = &devices.device_context;
        let corners = surface.corner_radii;
        let mut params = [
            0.,
            0.,
            w as f32,
            h as f32,
            bounds.left().0,
            bounds.top().0,
            bounds.size.width.0,
            bounds.size.height.0,
            corners.top_left.0,
            corners.top_right.0,
            corners.bottom_right.0,
            corners.bottom_left.0,
            0.,
            0.,
            surface.opacity,
            0.,
        ];
        let draw = |src: &Texture,
                    dst: &Option<ID3D11RenderTargetView>,
                    params: &[f32; 16]|
         -> Result<()> {
            update_buffer(ctx, &self.params, slice::from_ref(params))?;
            unsafe {
                ctx.OMSetRenderTargets(Some(slice::from_ref(dst)), None);
                ctx.PSSetShaderResources(0, Some(&[Some(src.input.clone())]));
                ctx.Draw(4, 0);
                ctx.PSSetShaderResources(0, Some(&[None]));
            }
            Ok(())
        };
        unsafe {
            ctx.OMSetRenderTargets(None, None);
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vertex, None);
            ctx.PSSetShader(&self.fragment, None);
            ctx.PSSetConstantBuffers(2, Some(&[Some(self.params.clone())]));
            ctx.PSSetSamplers(0, Some(slice::from_ref(&globals.sampler)));
        }
        // 即使更新参数失败也恢复目标，后续控件仍可正常绘制。
        let result = (|| -> Result<()> {
            if key.is_none() || buffers.cached != key {
                buffers.cached = None;
                unsafe {
                    ctx.CopySubresourceRegion(
                        &buffers.source.texture,
                        0,
                        0,
                        0,
                        0,
                        target,
                        0,
                        Some(&region),
                    );
                }
                set_viewport(ctx, w as f32, h as f32);
                // 复用结果纹理做预过滤，避免大倍率缩小时只取每个区域的中心像素。
                let input = if factor > 1 {
                    params[12] = factor as f32;
                    params[15] = 1.;
                    draw(&buffers.source, &buffers.result.output, &params)?;
                    &buffers.result
                } else {
                    &buffers.source
                };
                params[15] = 0.;
                params[12] = radius * w as f32 / width as f32;
                draw(input, &buffers.horizontal.output, &params)?;
                params[12] = 0.;
                params[13] = radius * h as f32 / height as f32;
                draw(&buffers.horizontal, &buffers.result.output, &params)?;
                buffers.cached = key;
            }
            params[..4].copy_from_slice(&[
                region.left as f32,
                region.top as f32,
                width as f32,
                height as f32,
            ]);
            params[15] = 2.;
            unsafe {
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: x,
                    TopLeftY: y,
                    Width: right - x,
                    Height: bottom - y,
                    ..viewport
                }]));
                ctx.PSSetShaderResources(3, Some(&[Some(buffers.source.input.clone())]));
            }
            draw(&buffers.result, output, &params)
        })();
        unsafe {
            ctx.PSSetShaderResources(3, Some(&[None]));
            ctx.OMSetRenderTargets(Some(slice::from_ref(output)), depth);
            ctx.RSSetViewports(Some(&[viewport]));
        }
        result
    }
}
