//! Optional EXT mesh support. Unsupported devices keep replaying ordinary graphics;
//! mesh pipelines fail with a named reason instead of calling an unavailable entry point.
//! Console call facts reported by an independent implementation [unverified]
//! (DispatchMeshX): the direct X form uses graphics roots and dispatches (x, 1, 1).

use super::draw::Skip;
use crate::d3d12::command::Command;
use crate::shader::io::MeshIo;
use ash::{ext::mesh_shader, vk, Instance};

#[derive(Clone, Copy, Debug)]
pub(super) struct Support {
    pub task: bool,
    pub mesh_count: [u32; 3],
    pub mesh_total: u32,
    pub task_count: [u32; 3],
    pub task_total: u32,
    pub invocations: u32,
    pub size: [u32; 3],
    pub vertices: u32,
    pub primitives: u32,
    pub shared: u32,
    pub varying_locations: u32,
    pub output_bytes: u32,
    pub vertex_granularity: u32,
}

impl Support {
    pub fn query(instance: &Instance, phys: vk::PhysicalDevice) -> Option<Self> {
        // SAFETY: queries on a physical device of this instance; extension structs are
        // chained only when the extension is advertised.
        unsafe {
            let exts = instance.enumerate_device_extension_properties(phys).ok()?;
            if !exts
                .iter()
                .any(|e| e.extension_name_as_c_str() == Ok(mesh_shader::NAME))
            {
                return None;
            }
            let mut f = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f);
            instance.get_physical_device_features2(phys, &mut f2);
            if f.mesh_shader == 0 {
                return None;
            }
            let mut p = vk::PhysicalDeviceMeshShaderPropertiesEXT::default();
            let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut p);
            instance.get_physical_device_properties2(phys, &mut p2);
            Some(Self {
                task: f.task_shader != 0,
                mesh_count: p.max_mesh_work_group_count,
                mesh_total: p.max_mesh_work_group_total_count,
                task_count: p.max_task_work_group_count,
                task_total: p.max_task_work_group_total_count,
                invocations: p.max_mesh_work_group_invocations,
                size: p.max_mesh_work_group_size,
                vertices: p.max_mesh_output_vertices,
                primitives: p.max_mesh_output_primitives,
                shared: p.max_mesh_shared_memory_size,
                varying_locations: (p.max_mesh_output_components / 4).min(32),
                output_bytes: p
                    .max_mesh_output_memory_size
                    .min(p.max_mesh_payload_and_output_memory_size),
                vertex_granularity: p.mesh_output_per_vertex_granularity,
            })
        }
    }

    pub fn check_io(&self, io: &MeshIo) -> Result<(), String> {
        for (got, max, what) in [
            (
                io.group_lanes,
                self.invocations.min(self.size[0]),
                "mesh workgroup invocations",
            ),
            (io.max_vertices, self.vertices, "mesh output vertices"),
            (io.max_primitives, self.primitives, "mesh output primitives"),
            // The emitter adds one workgroup dword for the allocation counts, and may add two
            // per console wave for first-lane exchanges.
            (
                io.lds_bytes
                    .saturating_add(4 + 8 * io.group_lanes.div_ceil(64)),
                self.shared,
                "mesh shared memory bytes",
            ),
        ] {
            if got > max {
                return Err(format!("{what}: {got} exceeds device limit {max}"));
            }
        }
        Ok(())
    }

    /// A conservative reservation for the linked interface emitted by this translator:
    /// parameters of the channels their link packs, vec4 unless packed (including split half transports), Position, four clip distances per listed clip output (at most eight).
    /// Primitive indices do not consume mesh output memory (Vulkan mesh output formula).
    pub fn check_outputs(&self, io: &MeshIo) -> Result<(), String> {
        let locations: std::collections::BTreeSet<u32> = io
            .params
            .values()
            .copied()
            .chain(io.halves.values().filter_map(|h| match h {
                crate::shader::io::HalfInput::Interpolated { high } => *high,
                _ => None,
            }))
            .collect();
        let located: u64 = locations
            .iter()
            .map(|l| {
                io.packs
                    .get(l)
                    .map_or(4, |p| p.iter().filter(|c| c.is_some()).count() as u64)
            })
            .sum();
        let components = 4
            + located
            + if io.clip {
                4 * u64::from(io.clip_outputs.clamp(1, 2))
            } else {
                0
            };
        let vertices =
            u64::from(io.max_vertices).next_multiple_of(u64::from(self.vertex_granularity.max(1)));
        let bytes = 4 * components * vertices;
        if components > u64::from(self.varying_locations) * 4
            || bytes > u64::from(self.output_bytes)
        {
            return Err(format!("mesh output reservation: {components} components ({located} located in {} locations, {} clip outputs), {vertices} vertices, {bytes} bytes exceed device limits {} components, {} bytes",
                locations.len(), io.clip_outputs, self.varying_locations * 4, self.output_bytes));
        }
        Ok(())
    }

    pub fn check_groups(&self, groups: [u32; 3], task: bool) -> Result<(), String> {
        let (count, total) = if task {
            (self.task_count, self.task_total)
        } else {
            (self.mesh_count, self.mesh_total)
        };
        let product = groups
            .iter()
            .try_fold(1u64, |n, &g| n.checked_mul(u64::from(g)));
        if groups.iter().zip(count).any(|(&g, max)| g > max)
            || product.is_none_or(|n| n > u64::from(total))
        {
            return Err(format!(
                "mesh group counts {groups:?} exceed device limits {count:?}, total {total}"
            ));
        }
        Ok(())
    }
}

pub(super) fn groups(c: &Command) -> Result<[u32; 3], Skip> {
    match c {
        Command::DispatchMesh { x, y, z } => Ok([*x, *y, *z]),
        Command::DispatchMeshX {
            x,
            flags,
            indirect,
            payload,
        } => {
            if *indirect != 0 || *payload != 0 || *flags != 0 {
                return Err(Skip::State(format!(
                    "DispatchMeshX flags {flags:#x}, indirect {indirect:#x}, payload {payload:#x} are not supported"
                )));
            }
            Ok([*x, 1, 1])
        }
        _ => unreachable!("only mesh commands"),
    }
}
