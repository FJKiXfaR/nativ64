//! Test-only Vulkan runner for translated DXBC programs (set `NATIV64_SPIRV_RUN=1`, and
//! `NATIV64_SPIRV_DEVICE=<name substring>` to pick the device). Resources are bound by the
//! D3D11 mapping of `translate`: constant buffers in set 0, textures and raw/structured
//! `t#` buffers in set 1, samplers in set 2, UAVs in set 3, binding = register (plus the
//! `PS_*_BASE` offsets of `translate` for a fragment-stage run).

use ash::vk;
use std::sync::{Mutex, OnceLock};

pub fn enabled() -> bool {
    std::env::var_os("NATIV64_SPIRV_RUN").is_some()
}

/// A resource to bind. Data is in dwords.
pub enum Res {
    /// Constant buffer `b#` (set 0).
    Cbuf(u32, Vec<u32>),
    /// Raw/structured `t#` (set 1), read-only.
    Srv(u32, Vec<u32>),
    /// Raw/structured `u#` (set 3), read back after the run.
    Uav(u32, Vec<u32>),
    /// Sampled 2D image `t#` in `format` (RGBA32 float or uint: four dwords a texel; `D32_SFLOAT`:
    /// one), `levels[mip]` the dwords of that level, rows packed.
    Tex2d {
        slot: u32,
        format: vk::Format,
        size: [u32; 2],
        levels: Vec<Vec<u32>>,
    },
    /// Sampler `s#`; `compare` makes it a `<=` comparison sampler.
    Sampler {
        slot: u32,
        linear: bool,
        compare: bool,
    },
    /// A storage 2D image `u#` of `format` with one dword per texel, read back after the run.
    UavImage {
        slot: u32,
        format: vk::Format,
        size: [u32; 2],
        texels: Vec<u32>,
    },
}

pub struct Dev {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
    qfam: u32,
    mp: vk::PhysicalDeviceMemoryProperties,
    /// `shaderDenormFlushToZeroFloat32`.
    pub ftz32: bool,
}

fn aspect(format: vk::Format) -> vk::ImageAspectFlags {
    if format == vk::Format::D32_SFLOAT {
        vk::ImageAspectFlags::DEPTH
    } else {
        vk::ImageAspectFlags::COLOR
    }
}

fn e<T: std::fmt::Debug>(x: T) -> String {
    format!("{x:?}")
}

static DEV: OnceLock<Mutex<Result<Dev, String>>> = OnceLock::new();

/// The shared device, `None` when the tests are not enabled.
pub fn dev() -> Option<std::sync::MutexGuard<'static, Result<Dev, String>>> {
    if !enabled() {
        return None;
    }
    Some(
        DEV.get_or_init(|| Mutex::new(Dev::new()))
            .lock()
            .unwrap_or_else(|p| p.into_inner()),
    )
}

// the device is only ever used under the mutex
unsafe impl Send for Dev {}

enum Stage<'a> {
    Compute {
        words: &'a [u32],
        groups: [u32; 3],
    },
    Frag {
        vs: &'a [u32],
        ps: &'a [u32],
        size: [u32; 2],
    },
}

const RGBA32F: vk::Format = vk::Format::R32G32B32A32_SFLOAT;

struct Buf {
    buf: vk::Buffer,
    _mem: vk::DeviceMemory,
    ptr: *mut u32,
}

impl Dev {
    fn new() -> Result<Self, String> {
        let want = std::env::var("NATIV64_SPIRV_DEVICE").unwrap_or_default();
        let _loader = crate::backend::vk::loader_lock();
        let entry = crate::backend::vk::entry().map_err(|e| e.to_string())?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )
        }
        .map_err(e)?;
        let mut pick = None;
        for d in unsafe { instance.enumerate_physical_devices() }.map_err(e)? {
            let p = unsafe { instance.get_physical_device_properties(d) };
            let name = p
                .device_name_as_c_str()
                .map(|c| c.to_string_lossy().to_string())
                .unwrap_or_default();
            if pick.is_none() && name.contains(&want) {
                pick = Some((d, name));
            }
        }
        let (pd, name) = pick.ok_or("no matching Vulkan device")?;
        eprintln!("dxbc run on {name}");
        let qfam = unsafe { instance.get_physical_device_queue_family_properties(pd) }
            .iter()
            .position(|f| {
                f.queue_flags
                    .contains(vk::QueueFlags::COMPUTE | vk::QueueFlags::GRAPHICS)
            })
            .ok_or("no queue")? as u32;
        let prio = [1.0f32];
        let qi = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(qfam)
            .queue_priorities(&prio)];
        let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut f2 = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut f12)
            .push_next(&mut f13);
        unsafe { instance.get_physical_device_features2(pd, &mut f2) };
        // D3D11 resources are not range-checked by the device: the translation does it
        f2.features.robust_buffer_access = 0;
        let mut fc = vk::PhysicalDeviceFloatControlsProperties::default();
        let mut pr = vk::PhysicalDeviceProperties2::default().push_next(&mut fc);
        unsafe { instance.get_physical_device_properties2(pd, &mut pr) };
        eprintln!(
            "ftz32 {} preserve32 {}",
            fc.shader_denorm_flush_to_zero_float32, fc.shader_denorm_preserve_float32
        );
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&qi)
            .push_next(&mut f2);
        let device = unsafe { instance.create_device(pd, &info, None) }.map_err(e)?;
        let queue = unsafe { device.get_device_queue(qfam, 0) };
        let mp = unsafe { instance.get_physical_device_memory_properties(pd) };
        Ok(Self {
            _entry: entry,
            instance,
            device,
            queue,
            qfam,
            mp,
            ftz32: fc.shader_denorm_flush_to_zero_float32 != 0,
        })
    }

    fn mem_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.mp.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && self.mp.memory_types[i as usize]
                    .property_flags
                    .contains(flags)
        })
    }

    fn host_buf(&self, dwords: usize, usage: vk::BufferUsageFlags) -> Result<Buf, String> {
        let size = 4 * dwords.max(1) as u64;
        let d = &self.device;
        unsafe {
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage),
                    None,
                )
                .map_err(e)?;
            let req = d.get_buffer_memory_requirements(buf);
            let ty = self
                .mem_type(
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
                .ok_or("no host memory")?;
            let mem = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ty),
                    None,
                )
                .map_err(e)?;
            d.bind_buffer_memory(buf, mem, 0).map_err(e)?;
            let ptr = d
                .map_memory(mem, 0, size, vk::MemoryMapFlags::empty())
                .map_err(e)? as *mut u32;
            std::ptr::write_bytes(ptr, 0, dwords.max(1));
            Ok(Buf {
                buf,
                _mem: mem,
                ptr,
            })
        }
    }

    fn image(
        &self,
        format: vk::Format,
        size: [u32; 2],
        mips: u32,
        usage: vk::ImageUsageFlags,
    ) -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView), String> {
        let d = &self.device;
        unsafe {
            let img = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D {
                            width: size[0],
                            height: size[1],
                            depth: 1,
                        })
                        .mip_levels(mips)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(e)?;
            let req = d.get_image_memory_requirements(img);
            let ty = self
                .mem_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .or_else(|| self.mem_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty()))
                .ok_or("no image memory")?;
            let mem = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ty),
                    None,
                )
                .map_err(e)?;
            d.bind_image_memory(img, mem, 0).map_err(e)?;
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(img)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: aspect(format),
                            base_mip_level: 0,
                            level_count: mips,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    None,
                )
                .map_err(e)?;
            Ok((img, mem, view))
        }
    }

    /// Runs a compute module (entry `main`) over `groups` workgroups and returns the content
    /// of every `Uav` and `UavImage` resource, in the order they were given.
    pub fn run(
        &self,
        words: &[u32],
        groups: [u32; 3],
        res: &[Res],
    ) -> Result<Vec<Vec<u32>>, String> {
        Ok(self.run_stage(Stage::Compute { words, groups }, res)?.0)
    }

    /// Draws one full-screen triangle (the vertex shader positions it from `vertex_id`) into a
    /// `size` RGBA32F target. Returns the resources as `run` does and the target's dwords
    /// (four a pixel, row by row).
    pub fn draw(
        &self,
        vs: &[u32],
        ps: &[u32],
        size: [u32; 2],
        res: &[Res],
    ) -> Result<(Vec<Vec<u32>>, Vec<u32>), String> {
        self.run_stage(Stage::Frag { vs, ps, size }, res)
    }

    fn run_stage(&self, st: Stage, res: &[Res]) -> Result<(Vec<Vec<u32>>, Vec<u32>), String> {
        let d = &self.device;
        unsafe {
            // descriptor layout of the four sets
            let mut binds: [Vec<vk::DescriptorSetLayoutBinding>; 4] = Default::default();
            let all = vk::ShaderStageFlags::ALL;
            // a pixel shader declares its resources at `PS_*_BASE + register`
            let frag = matches!(st, Stage::Frag { .. });
            let (cb, tx, sp) = if frag {
                (
                    crate::dxbc::translate::PS_CBUFFER_BASE,
                    crate::dxbc::translate::PS_TEXTURE_BASE,
                    crate::dxbc::translate::PS_SAMPLER_BASE,
                )
            } else {
                (0, 0, 0)
            };
            for r in res {
                let (set, binding, ty) = match r {
                    Res::Cbuf(b, _) => (0, *b + cb, vk::DescriptorType::UNIFORM_BUFFER),
                    Res::Srv(b, _) => (1, *b + tx, vk::DescriptorType::STORAGE_BUFFER),
                    Res::Uav(b, _) => (3, *b, vk::DescriptorType::STORAGE_BUFFER),
                    Res::Tex2d { slot, .. } => (1, *slot + tx, vk::DescriptorType::SAMPLED_IMAGE),
                    Res::Sampler { slot, .. } => (2, *slot + sp, vk::DescriptorType::SAMPLER),
                    Res::UavImage { slot, .. } => (3, *slot, vk::DescriptorType::STORAGE_IMAGE),
                };
                binds[set].push(
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding)
                        .descriptor_type(ty)
                        .descriptor_count(1)
                        .stage_flags(all),
                );
            }
            let set_layouts: Vec<_> = binds
                .iter()
                .map(|b| {
                    d.create_descriptor_set_layout(
                        &vk::DescriptorSetLayoutCreateInfo::default().bindings(b),
                        None,
                    )
                    .map_err(e)
                })
                .collect::<Result<_, _>>()?;
            let layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts),
                    None,
                )
                .map_err(e)?;
            let module = |w: &[u32]| {
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(w), None)
                    .map_err(e)
            };
            let (pipeline, point) = match &st {
                Stage::Compute { words, .. } => (
                    d.create_compute_pipelines(
                        vk::PipelineCache::null(),
                        &[vk::ComputePipelineCreateInfo::default()
                            .stage(
                                vk::PipelineShaderStageCreateInfo::default()
                                    .stage(vk::ShaderStageFlags::COMPUTE)
                                    .module(module(words)?)
                                    .name(c"main"),
                            )
                            .layout(layout)],
                        None,
                    )
                    .map_err(|(_, x)| e(x))?[0],
                    vk::PipelineBindPoint::COMPUTE,
                ),
                Stage::Frag { vs, ps, size } => {
                    let stages = [
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::VERTEX)
                            .module(module(vs)?)
                            .name(c"main"),
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::FRAGMENT)
                            .module(module(ps)?)
                            .name(c"main"),
                    ];
                    let vin = vk::PipelineVertexInputStateCreateInfo::default();
                    let ia = vk::PipelineInputAssemblyStateCreateInfo::default()
                        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
                    let vp = [vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: size[0] as f32,
                        height: size[1] as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    }];
                    let sc = [vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: vk::Extent2D {
                            width: size[0],
                            height: size[1],
                        },
                    }];
                    let vps = vk::PipelineViewportStateCreateInfo::default()
                        .viewports(&vp)
                        .scissors(&sc);
                    let rs = vk::PipelineRasterizationStateCreateInfo::default()
                        .polygon_mode(vk::PolygonMode::FILL)
                        .cull_mode(vk::CullModeFlags::NONE)
                        .line_width(1.0);
                    let ms = vk::PipelineMultisampleStateCreateInfo::default()
                        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
                    let att = [vk::PipelineColorBlendAttachmentState::default()
                        .color_write_mask(vk::ColorComponentFlags::RGBA)];
                    let cbs = vk::PipelineColorBlendStateCreateInfo::default().attachments(&att);
                    let fmts = [RGBA32F];
                    let mut rend =
                        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&fmts);
                    (
                        d.create_graphics_pipelines(
                            vk::PipelineCache::null(),
                            &[vk::GraphicsPipelineCreateInfo::default()
                                .stages(&stages)
                                .vertex_input_state(&vin)
                                .input_assembly_state(&ia)
                                .viewport_state(&vps)
                                .rasterization_state(&rs)
                                .multisample_state(&ms)
                                .color_blend_state(&cbs)
                                .layout(layout)
                                .push_next(&mut rend)],
                            None,
                        )
                        .map_err(|(_, x)| e(x))?[0],
                        vk::PipelineBindPoint::GRAPHICS,
                    )
                }
            };
            let sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(16),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(16),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(16),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::SAMPLER)
                    .descriptor_count(16),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(16),
            ];
            let pool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(4)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(e)?;
            let sets = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(pool)
                        .set_layouts(&set_layouts),
                )
                .map_err(e)?;

            // resources
            enum Out {
                Buf(Buf, usize),
                Img(vk::Image, Buf, [u32; 2]),
            }
            struct Up {
                img: vk::Image,
                stage: Buf,
                size: [u32; 2],
                offs: Vec<(u32, [u32; 2], usize)>,
                fmt: vk::Format,
            }
            let mut outs: Vec<Out> = Vec::new();
            let mut ups: Vec<Up> = Vec::new();
            let mut buf_infos: Vec<(usize, u32, vk::DescriptorType, vk::DescriptorBufferInfo)> =
                Vec::new();
            let mut img_infos: Vec<(usize, u32, vk::DescriptorType, vk::DescriptorImageInfo)> =
                Vec::new();
            let mut tex_images = Vec::new(); // (image, mips, sampled)
            let mut store_images = Vec::new(); // image
            let mut keep_bufs = Vec::new();
            for r in res {
                match r {
                    Res::Cbuf(b, data) | Res::Srv(b, data) | Res::Uav(b, data) => {
                        let (set, ty, usage) = match r {
                            Res::Cbuf(..) => (
                                0,
                                vk::DescriptorType::UNIFORM_BUFFER,
                                vk::BufferUsageFlags::UNIFORM_BUFFER,
                            ),
                            Res::Srv(..) => (
                                1,
                                vk::DescriptorType::STORAGE_BUFFER,
                                vk::BufferUsageFlags::STORAGE_BUFFER,
                            ),
                            _ => (
                                3,
                                vk::DescriptorType::STORAGE_BUFFER,
                                vk::BufferUsageFlags::STORAGE_BUFFER,
                            ),
                        };
                        let buf = self.host_buf(data.len(), usage)?;
                        std::ptr::copy_nonoverlapping(data.as_ptr(), buf.ptr, data.len());
                        let b = match r {
                            Res::Cbuf(..) => *b + cb,
                            Res::Srv(..) => *b + tx,
                            _ => *b,
                        };
                        buf_infos.push((
                            set,
                            b,
                            ty,
                            vk::DescriptorBufferInfo::default()
                                .buffer(buf.buf)
                                .range(vk::WHOLE_SIZE),
                        ));
                        if matches!(r, Res::Uav(..)) {
                            outs.push(Out::Buf(buf, data.len()));
                        } else {
                            keep_bufs.push(buf);
                        }
                    }
                    Res::Tex2d {
                        slot,
                        format,
                        size,
                        levels,
                    } => {
                        let mips = levels.len() as u32;
                        let (img, _m, view) = self.image(
                            *format,
                            *size,
                            mips,
                            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                        )?;
                        let total: usize = levels.iter().map(|l| l.len()).sum();
                        let stage = self.host_buf(total, vk::BufferUsageFlags::TRANSFER_SRC)?;
                        let mut at = 0;
                        let mut offs = Vec::new();
                        for (m, l) in levels.iter().enumerate() {
                            let sz = [(size[0] >> m).max(1), (size[1] >> m).max(1)];
                            std::ptr::copy_nonoverlapping(l.as_ptr(), stage.ptr.add(at), l.len());
                            offs.push((m as u32, sz, at));
                            at += l.len();
                        }
                        ups.push(Up {
                            img,
                            stage,
                            size: *size,
                            offs,
                            fmt: *format,
                        });
                        tex_images.push((img, mips));
                        img_infos.push((
                            1,
                            *slot + tx,
                            vk::DescriptorType::SAMPLED_IMAGE,
                            vk::DescriptorImageInfo::default()
                                .image_view(view)
                                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                        ));
                    }
                    Res::Sampler {
                        slot,
                        linear,
                        compare,
                    } => {
                        let f = if *linear {
                            vk::Filter::LINEAR
                        } else {
                            vk::Filter::NEAREST
                        };
                        let s = d
                            .create_sampler(
                                &vk::SamplerCreateInfo::default()
                                    .mag_filter(f)
                                    .min_filter(f)
                                    .mipmap_mode(if *linear {
                                        vk::SamplerMipmapMode::LINEAR
                                    } else {
                                        vk::SamplerMipmapMode::NEAREST
                                    })
                                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                                    .compare_enable(*compare)
                                    .compare_op(vk::CompareOp::LESS_OR_EQUAL)
                                    .max_lod(16.0),
                                None,
                            )
                            .map_err(e)?;
                        img_infos.push((
                            2,
                            *slot + sp,
                            vk::DescriptorType::SAMPLER,
                            vk::DescriptorImageInfo::default().sampler(s),
                        ));
                    }
                    Res::UavImage {
                        slot,
                        format,
                        size,
                        texels,
                    } => {
                        let (img, _m, view) = self.image(
                            *format,
                            *size,
                            1,
                            vk::ImageUsageFlags::STORAGE
                                | vk::ImageUsageFlags::TRANSFER_DST
                                | vk::ImageUsageFlags::TRANSFER_SRC,
                        )?;
                        let stage =
                            self.host_buf(texels.len(), vk::BufferUsageFlags::TRANSFER_SRC)?;
                        std::ptr::copy_nonoverlapping(texels.as_ptr(), stage.ptr, texels.len());
                        ups.push(Up {
                            img,
                            stage,
                            size: *size,
                            offs: vec![(0, *size, 0)],
                            fmt: *format,
                        });
                        store_images.push(img);
                        let rb = self.host_buf(texels.len(), vk::BufferUsageFlags::TRANSFER_DST)?;
                        outs.push(Out::Img(img, rb, *size));
                        img_infos.push((
                            3,
                            *slot,
                            vk::DescriptorType::STORAGE_IMAGE,
                            vk::DescriptorImageInfo::default()
                                .image_view(view)
                                .image_layout(vk::ImageLayout::GENERAL),
                        ));
                    }
                }
            }
            let mut writes = Vec::new();
            for (set, b, ty, info) in &buf_infos {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[*set])
                        .dst_binding(*b)
                        .descriptor_type(*ty)
                        .buffer_info(std::slice::from_ref(info)),
                );
            }
            for (set, b, ty, info) in &img_infos {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(sets[*set])
                        .dst_binding(*b)
                        .descriptor_type(*ty)
                        .image_info(std::slice::from_ref(info)),
                );
            }
            d.update_descriptor_sets(&writes, &[]);

            let target = match &st {
                Stage::Frag { size, .. } => {
                    let (img, _m, view) = self.image(
                        RGBA32F,
                        *size,
                        1,
                        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                    )?;
                    let rb = self.host_buf(
                        4 * (size[0] * size[1]) as usize,
                        vk::BufferUsageFlags::TRANSFER_DST,
                    )?;
                    Some((img, view, rb, *size))
                }
                Stage::Compute { .. } => None,
            };
            // commands
            let cpool = d
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(self.qfam),
                    None,
                )
                .map_err(e)?;
            let cb = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(cpool)
                        .command_buffer_count(1),
                )
                .map_err(e)?[0];
            d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())
                .map_err(e)?;
            let range = |mips, fmt| vk::ImageSubresourceRange {
                aspect_mask: aspect(fmt),
                base_mip_level: 0,
                level_count: mips,
                base_array_layer: 0,
                layer_count: 1,
            };
            let barrier = |img, mips, fmt, from, to, sa, da| {
                vk::ImageMemoryBarrier::default()
                    .image(img)
                    .old_layout(from)
                    .new_layout(to)
                    .src_access_mask(sa)
                    .dst_access_mask(da)
                    .subresource_range(range(mips, fmt))
            };
            let pre: Vec<_> = ups
                .iter()
                .map(|u| {
                    barrier(
                        u.img,
                        u.offs.len() as u32,
                        u.fmt,
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::AccessFlags::empty(),
                        vk::AccessFlags::TRANSFER_WRITE,
                    )
                })
                .collect();
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &pre,
            );
            for u in &ups {
                for &(m, sz, off) in &u.offs {
                    d.cmd_copy_buffer_to_image(
                        cb,
                        u.stage.buf,
                        u.img,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy::default()
                            .buffer_offset(4 * off as u64)
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: aspect(u.fmt),
                                mip_level: m,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width: sz[0],
                                height: sz[1],
                                depth: 1,
                            })],
                    );
                }
                let _ = u.size;
            }
            let post: Vec<_> = ups
                .iter()
                .map(|u| {
                    let sampled = tex_images.iter().any(|t| t.0 == u.img);
                    barrier(
                        u.img,
                        u.offs.len() as u32,
                        u.fmt,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        if sampled {
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                        } else {
                            vk::ImageLayout::GENERAL
                        },
                        vk::AccessFlags::TRANSFER_WRITE,
                        vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
                    )
                })
                .collect();
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &post,
            );
            d.cmd_bind_pipeline(cb, point, pipeline);
            d.cmd_bind_descriptor_sets(cb, point, layout, 0, &sets, &[]);
            match (&st, &target) {
                (Stage::Compute { groups, .. }, _) => {
                    d.cmd_dispatch(cb, groups[0], groups[1], groups[2])
                }
                (_, Some((img, view, _, size))) => {
                    let to_att = barrier(
                        *img,
                        1,
                        RGBA32F,
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::AccessFlags::empty(),
                        vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    );
                    d.cmd_pipeline_barrier(
                        cb,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_att],
                    );
                    let att = [vk::RenderingAttachmentInfo::default()
                        .image_view(*view)
                        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .load_op(vk::AttachmentLoadOp::CLEAR)
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .clear_value(vk::ClearValue {
                            color: vk::ClearColorValue { float32: [0.0; 4] },
                        })];
                    let info = vk::RenderingInfo::default()
                        .render_area(vk::Rect2D {
                            offset: vk::Offset2D { x: 0, y: 0 },
                            extent: vk::Extent2D {
                                width: size[0],
                                height: size[1],
                            },
                        })
                        .layer_count(1)
                        .color_attachments(&att);
                    d.cmd_begin_rendering(cb, &info);
                    d.cmd_draw(cb, 3, 1, 0, 0);
                    d.cmd_end_rendering(cb);
                    let to_src = barrier(
                        *img,
                        1,
                        RGBA32F,
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        vk::AccessFlags::TRANSFER_READ,
                    );
                    d.cmd_pipeline_barrier(
                        cb,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_src],
                    );
                }
                _ => unreachable!(),
            }
            let rb: Vec<_> = store_images
                .iter()
                .map(|&i| {
                    barrier(
                        i,
                        1,
                        vk::Format::R32_UINT,
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        vk::AccessFlags::SHADER_WRITE,
                        vk::AccessFlags::TRANSFER_READ,
                    )
                })
                .collect();
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &rb,
            );
            for o in &outs {
                if let Out::Img(img, buf, size) = o {
                    d.cmd_copy_image_to_buffer(
                        cb,
                        *img,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        buf.buf,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width: size[0],
                                height: size[1],
                                depth: 1,
                            })],
                    );
                }
            }
            if let Some((img, _, rb, size)) = &target {
                d.cmd_copy_image_to_buffer(
                    cb,
                    *img,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    rb.buf,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(vk::ImageSubresourceLayers {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            base_array_layer: 0,
                            layer_count: 1,
                        })
                        .image_extent(vk::Extent3D {
                            width: size[0],
                            height: size[1],
                            depth: 1,
                        })],
                );
            }
            d.end_command_buffer(cb).map_err(e)?;
            let fence = d
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(e)?;
            let cbs = [cb];
            d.queue_submit(
                self.queue,
                &[vk::SubmitInfo::default().command_buffers(&cbs)],
                fence,
            )
            .map_err(e)?;
            d.wait_for_fences(&[fence], true, 30_000_000_000)
                .map_err(e)?;
            let mut result = Vec::new();
            for o in &outs {
                // host-coherent: the device writes are visible after the fence
                let (b, n) = match o {
                    Out::Buf(b, n) => (b, *n),
                    Out::Img(_, b, s) => (b, (s[0] * s[1]) as usize),
                };
                result.push(std::slice::from_raw_parts(b.ptr, n).to_vec());
            }
            // the process exits right after the tests: resources are not released one by one
            d.destroy_fence(fence, None);
            d.destroy_command_pool(cpool, None);
            d.destroy_pipeline(pipeline, None);
            d.destroy_pipeline_layout(layout, None);
            d.destroy_descriptor_pool(pool, None);
            let _ = (&keep_bufs, &self.instance);
            let color = match &target {
                Some((_, _, rb, size)) => {
                    std::slice::from_raw_parts(rb.ptr, 4 * (size[0] * size[1]) as usize).to_vec()
                }
                None => Vec::new(),
            };
            Ok((result, color))
        }
    }
}
