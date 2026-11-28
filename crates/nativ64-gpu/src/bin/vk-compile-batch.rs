//! Compiles a list of shader modules through the driver's compiler **without the title**: the
//! offline half of "precompile every shader", and the batch version of `vk-compile` for finding
//! the module that crashes the driver (the last line printed before the crash names it).
//!
//!   vk-compile-batch --batch <list> [--shard <i> <n>] [--samples <n>]
//!
//! Each line of `<list>` is `<stage> <path>` with stage one of compute, vertex, pixel, mesh. A
//! module is compiled by making a pipeline of its stage: compute alone, vertex with no fragment
//! (rasterization off), pixel with a generated empty vertex stage, mesh alone.
use ash::vk;

fn read(path: &str) -> Vec<u32> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// `void main() {}` as SPIR-V (`spirv-as` on a two-line shader): what a pixel module is paired
/// with.
const EMPTY_VERTEX: [u32; 42] = [
    0x07230203, 0x00010600, 0x00070000, 0x00000006, 0x00000000, 0x00020011, 0x00000001, 0x0006000b,
    0x00000001, 0x4c534c47, 0x6474732e, 0x3035342e, 0x00000000, 0x0003000e, 0x00000000, 0x00000001,
    0x0005000f, 0x00000000, 0x00000002, 0x6e69616d, 0x00000000, 0x00030003, 0x00000002, 0x000001c2,
    0x00040005, 0x00000002, 0x6e69616d, 0x00000000, 0x00020013, 0x00000003, 0x00030021, 0x00000004,
    0x00000003, 0x00050036, 0x00000003, 0x00000002, 0x00000000, 0x00000004, 0x000200f8, 0x00000005,
    0x000100fd, 0x00010038,
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut list = None;
    let mut shard = (0usize, 1usize);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--batch" => {
                list = args.get(i + 1).cloned();
                i += 2;
            }
            "--shard" => {
                shard = (
                    args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0),
                    args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(1),
                );
                i += 3;
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let Some(list) = list else {
        eprintln!("usage: vk-compile-batch --batch <list> [--shard i n]");
        std::process::exit(64);
    };
    let text = std::fs::read_to_string(&list).unwrap_or_else(|e| panic!("{list}: {e}"));
    let jobs: Vec<(String, String)> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| {
            let (stage, path) = l.trim().split_once(char::is_whitespace)?;
            Some((stage.to_string(), path.to_string()))
        })
        .enumerate()
        .filter(|(k, _)| k % shard.1 == shard.0)
        .map(|(_, j)| j)
        .collect();
    eprintln!("{} modules in shard {}/{}", jobs.len(), shard.0, shard.1);

    let entry = unsafe { ash::Entry::load() }.expect("the Vulkan loader");
    let app = vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 3, 0));
    let ii = vk::InstanceCreateInfo::default().application_info(&app);
    let instance = unsafe { entry.create_instance(&ii, None) }.expect("an instance");
    let want = std::env::var("NATIV64_GPU")
        .unwrap_or_default()
        .to_lowercase();
    let mut phys = unsafe { instance.enumerate_physical_devices() }.expect("devices");
    phys.sort_by_key(|&p| {
        let q = unsafe { instance.get_physical_device_properties(p) };
        let name = q
            .device_name_as_c_str()
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_default();
        let named = !want.is_empty() && name.to_lowercase().contains(&want);
        let discrete = q.device_type == vk::PhysicalDeviceType::DISCRETE_GPU;
        (!named, !discrete)
    });
    let phys = *phys.first().expect("a device");
    let queue = unsafe { instance.get_physical_device_queue_family_properties(phys) }
        .iter()
        .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE))
        .expect("a compute queue") as u32;
    let prio = [1.0f32];
    let qi = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue)
        .queue_priorities(&prio)];
    let core = vk::PhysicalDeviceFeatures::default().shader_int64(true);
    let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
        .buffer_device_address(true)
        .descriptor_indexing(true)
        .runtime_descriptor_array(true)
        .descriptor_binding_partially_bound(true)
        .shader_sampled_image_array_non_uniform_indexing(true)
        .shader_storage_image_array_non_uniform_indexing(true)
        .shader_storage_buffer_array_non_uniform_indexing(true);
    let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
    let has_mesh = unsafe { instance.enumerate_device_extension_properties(phys) }
        .unwrap_or_default()
        .iter()
        .any(|e| e.extension_name_as_c_str() == Ok(vk::EXT_MESH_SHADER_NAME));
    let mut mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default().mesh_shader(has_mesh);
    let mut f2 = vk::PhysicalDeviceFeatures2::default().features(core);
    let mut di = vk::DeviceCreateInfo::default()
        .queue_create_infos(&qi)
        .push_next(&mut f2)
        .push_next(&mut f12)
        .push_next(&mut f13);
    let exts: Vec<*const std::ffi::c_char> = if has_mesh {
        vec![vk::EXT_MESH_SHADER_NAME.as_ptr()]
    } else {
        Vec::new()
    };
    if has_mesh {
        di = di.enabled_extension_names(&exts).push_next(&mut mesh);
    }
    let device = unsafe { instance.create_device(phys, &di, None) }.expect("a device");
    let all = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
    let bind = |b: u32, ty, n: u32| {
        vk::DescriptorSetLayoutBinding::default()
            .binding(b)
            .descriptor_type(ty)
            .descriptor_count(n)
            .stage_flags(all)
    };
    let s0 = unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&[
                bind(0, vk::DescriptorType::SAMPLED_IMAGE, 1),
                bind(1, vk::DescriptorType::STORAGE_IMAGE, 1),
                bind(2, vk::DescriptorType::SAMPLER, 1),
            ]),
            None,
        )
    }
    .expect("set 0");
    let sets = [s0];
    let pc = [vk::PushConstantRange::default()
        .stage_flags(all)
        .offset(0)
        .size(8)];
    let layout = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&sets)
                .push_constant_ranges(&pc),
            None,
        )
    }
    .expect("layout");
    let make_module = |words: &[u32]| unsafe {
        device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(words), None)
            .expect("a module")
    };
    let dynamic = vec![
        vk::DynamicState::VIEWPORT,
        vk::DynamicState::SCISSOR,
        vk::DynamicState::PRIMITIVE_TOPOLOGY,
    ];
    let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
    let vi = vk::PipelineVertexInputStateCreateInfo::default();
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let vp = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rs = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
    let ms = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let cb = vk::PipelineColorBlendStateCreateInfo::default();
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&[vk::Format::B8G8R8A8_UNORM]);
    let (mut ok, mut failed) = (0u32, Vec::new());
    // the empty vertex module is only made when a pixel module needs it
    let mut empty = None;
    for (n, (stage, path)) in jobs.iter().enumerate() {
        let words = read(path);
        let module = make_module(&words);
        let made = match stage.as_str() {
            "compute" => {
                let st = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(module)
                    .name(c"main");
                let info = vk::ComputePipelineCreateInfo::default()
                    .stage(st)
                    .layout(layout);
                unsafe { device.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) }
                    .map(|p| p[0])
                    .map_err(|(_, e)| e.to_string())
            }
            "mesh" => {
                let st = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::MESH_EXT)
                    .module(module)
                    .name(c"main");
                let info = vk::GraphicsPipelineCreateInfo::default()
                    .stages(std::slice::from_ref(&st))
                    .vertex_input_state(&vi)
                    .input_assembly_state(&ia)
                    .viewport_state(&vp)
                    .rasterization_state(&rs)
                    .multisample_state(&ms)
                    .color_blend_state(&cb)
                    .dynamic_state(&dy)
                    .layout(layout)
                    .push_next(&mut rendering);
                unsafe {
                    device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
                }
                .map(|p| p[0])
                .map_err(|(_, e)| e.to_string())
            }
            "vertex" | "pixel" => {
                let e = *empty.get_or_insert_with(|| make_module(&EMPTY_VERTEX));
                let (vert, frag) = if stage == "vertex" {
                    (module, None)
                } else {
                    (e, Some(module))
                };
                let mut stages = vec![vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(vert)
                    .name(c"main")];
                if let Some(f) = frag {
                    stages.push(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::FRAGMENT)
                            .module(f)
                            .name(c"main"),
                    );
                }
                let info = vk::GraphicsPipelineCreateInfo::default()
                    .stages(&stages)
                    .vertex_input_state(&vi)
                    .input_assembly_state(&ia)
                    .viewport_state(&vp)
                    .rasterization_state(&rs)
                    .multisample_state(&ms)
                    .color_blend_state(&cb)
                    .dynamic_state(&dy)
                    .layout(layout)
                    .push_next(&mut rendering);
                unsafe {
                    device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
                }
                .map(|p| p[0])
                .map_err(|(_, e)| e.to_string())
            }
            other => panic!("unknown stage {other} in {list}"),
        };
        match made {
            Ok(p) => {
                ok += 1;
                unsafe { device.destroy_pipeline(p, None) };
            }
            Err(e) => failed.push(format!("{path}: {e}")),
        }
        unsafe { device.destroy_shader_module(module, None) };
        // the line is printed before the next compile, so a crash names the module after it
        eprintln!("compiled {}/{}", n + 1, jobs.len());
    }
    eprintln!(
        "shard {}/{}: {ok} compiled, {} failed",
        shard.0,
        shard.1,
        failed.len()
    );
    for f in &failed {
        eprintln!("FAILED {f}");
    }
    if !failed.is_empty() {
        std::process::exit(2);
    }
}
