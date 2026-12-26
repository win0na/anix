//! GPU bridge.
//!
//! The guest renders through Mesa: VirGL for OpenGL ES and Venus for Vulkan.
//! On the host, virglrenderer receives the virtio-gpu command stream and
//! renders through ANGLE over Metal (VirGL) or MoltenVK over Metal (Venus);
//! llvmpipe is the software fallback. [`CapabilityProbe`] selects that path at
//! startup from the host feature flags.
//!
//! [`GpuBridge`] models the rest of the handoff:
//!
//! - [`ResourceTable`] tracks guest GPU resources (buffers, textures, and
//!   renderbuffers), their host backing, reference counts, and byte accounting
//!   against a fixed budget.
//! - [`CommandBuffer`]s batch guest commands. [`GpuBridge::submit`] executes
//!   them in order and reports typed errors for unknown resources, missing
//!   usage flags, missing backing, and out-of-bounds transfers.
//! - [`GpuBridge::submit_frame`] hands a frame to the app: damage rectangles
//!   per resource and the readback requests the app resolves against its
//!   IOSurfaces or CPU copies.
//! - [`GpuBridge::reset`] tears the backend down for a guest reset, freeing
//!   resources and dropping queued work.
//!
//! Nothing here touches a platform API. The app layer maps [`GpuBackend`] to
//! real Metal, ANGLE, MoltenVK, or llvmpipe objects and [`Backing`] to an
//! IOSurface or a CPU allocation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::ops::{BitOr, BitOrAssign};

// ---------------------------------------------------------------------------
// Backend capability model
// ---------------------------------------------------------------------------

/// A host graphics backend the bridge can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GpuBackend {
    /// Guest Mesa VirGL through host virglrenderer and ANGLE over Metal.
    VirGl,
    /// Guest Mesa Venus through host virglrenderer and MoltenVK over Metal.
    Venus,
    /// llvmpipe, the software rasterizer and the last resort.
    Software,
}

impl GpuBackend {
    /// Every backend, in preference order.
    ///
    /// VirGL comes first because the Wayland compositor renders OpenGL ES,
    /// Venus serves Vulkan guests, and software is always last.
    pub const ALL: [Self; 3] = [Self::VirGl, Self::Venus, Self::Software];

    /// Whether the host features can run this backend.
    ///
    /// VirGL needs virglrenderer and ANGLE over Metal. Venus needs
    /// virglrenderer built with Venus support and MoltenVK. Software needs no
    /// host library, so it is always available.
    pub const fn is_available(self, features: HostFeatures) -> bool {
        match self {
            Self::VirGl => features.virglrenderer && features.angle_metal,
            Self::Venus => features.virglrenderer && features.venus && features.molten_vk,
            Self::Software => true,
        }
    }
}

/// Host feature flags read by [`CapabilityProbe`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostFeatures {
    /// ANGLE is present and renders through Metal.
    pub angle_metal: bool,
    /// MoltenVK is present.
    pub molten_vk: bool,
    /// virglrenderer is present.
    pub virglrenderer: bool,
    /// virglrenderer was built with Venus support.
    pub venus: bool,
    /// The llvmpipe software rasterizer is present.
    pub llvmpipe: bool,
}

impl HostFeatures {
    /// No host feature is present.
    pub const fn none() -> Self {
        Self {
            angle_metal: false,
            molten_vk: false,
            virglrenderer: false,
            venus: false,
            llvmpipe: false,
        }
    }

    /// Every host feature is present.
    pub const fn all() -> Self {
        Self {
            angle_metal: true,
            molten_vk: true,
            virglrenderer: true,
            venus: true,
            llvmpipe: true,
        }
    }
}

/// The backend order chosen by [`CapabilityProbe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// The best backend the host can run.
    pub preferred: GpuBackend,
    /// The rest of the usable backends, in the order to try them.
    pub fallbacks: Vec<GpuBackend>,
}

impl Capabilities {
    /// The full order, the preferred backend first.
    pub fn order(&self) -> Vec<GpuBackend> {
        let mut order = Vec::with_capacity(self.fallbacks.len() + 1);
        order.push(self.preferred);
        order.extend_from_slice(&self.fallbacks);
        order
    }
}

/// Selects the GPU backend path from the host's feature flags.
///
/// The probe never fails: software is always available, so even a host with
/// no graphics features gets a usable backend. The llvmpipe flag is
/// informational; the software fallback stays in the order either way
/// because the bridge always needs a last resort.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapabilityProbe {
    features: HostFeatures,
}

impl CapabilityProbe {
    /// Creates a probe over the given host features.
    pub const fn new(features: HostFeatures) -> Self {
        Self { features }
    }

    /// The host features the probe reads.
    pub const fn features(&self) -> HostFeatures {
        self.features
    }

    /// Returns the preferred backend and the fallback order.
    pub fn probe(&self) -> Capabilities {
        let mut usable = GpuBackend::ALL
            .into_iter()
            .filter(|backend| backend.is_available(self.features));
        let preferred = usable
            .next()
            .expect("the software backend is always available");
        Capabilities {
            preferred,
            fallbacks: usable.collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Formats and usage flags
// ---------------------------------------------------------------------------

/// Pixel layout of a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GpuFormat {
    /// 8-bit single channel.
    R8Unorm,
    /// 32-bit RGBA.
    Rgba8Unorm,
    /// 32-bit RGBA with sRGB encoding.
    Rgba8Srgb,
    /// 32-bit BGRA, the native IOSurface layout on Apple platforms.
    Bgra8Unorm,
    /// 32-bit BGRA with sRGB encoding.
    Bgra8Srgb,
    /// 16-bit float RGBA.
    Rgba16Float,
    /// 32-bit float single channel.
    R32Float,
    /// 32-bit depth.
    Depth32Float,
    /// Block-compressed ASTC, rejected because the bridge only carries
    /// uncompressed layouts.
    Astc4x4,
}

impl GpuFormat {
    /// Bytes per pixel of the uncompressed layout, or `None` when the bridge
    /// does not support the format.
    pub const fn bytes_per_pixel(self) -> Option<u32> {
        match self {
            Self::R8Unorm => Some(1),
            Self::Rgba8Unorm
            | Self::Rgba8Srgb
            | Self::Bgra8Unorm
            | Self::Bgra8Srgb
            | Self::R32Float
            | Self::Depth32Float => Some(4),
            Self::Rgba16Float => Some(8),
            Self::Astc4x4 => None,
        }
    }

    /// Whether the bridge supports the format.
    pub const fn is_supported(self) -> bool {
        self.bytes_per_pixel().is_some()
    }
}

/// Usage flags declared by a resource descriptor.
///
/// A command checks the flag it needs; for example a transfer write needs
/// [`Self::TRANSFER_DST`] and a draw target needs [`Self::RENDER_TARGET`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceUsage(u32);

impl ResourceUsage {
    /// No usage.
    pub const NONE: Self = Self(0);
    /// Can be a draw target.
    pub const RENDER_TARGET: Self = Self(1 << 0);
    /// Can be sampled by a draw.
    pub const SAMPLED: Self = Self(1 << 1);
    /// Can be the source of a transfer read or a readback.
    pub const TRANSFER_SRC: Self = Self(1 << 2);
    /// Can be the destination of a transfer write.
    pub const TRANSFER_DST: Self = Self(1 << 3);
    /// Can be used as storage.
    pub const STORAGE: Self = Self(1 << 4);
    /// Every flag.
    pub const ALL: Self = Self((1 << 5) - 1);

    /// The raw flag bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether every flag in `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for ResourceUsage {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for ResourceUsage {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

// ---------------------------------------------------------------------------
// Resource model
// ---------------------------------------------------------------------------

/// Stable identifier of a GPU resource.
///
/// The table allocates IDs monotonically and never reuses one, even across a
/// reset, so a stale ID always fails to look up instead of aliasing a new
/// resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(u64);

impl ResourceId {
    /// Wraps a raw identifier, for example one a guest command carried.
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Kind of GPU resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResourceKind {
    /// Linear byte buffer. `width` is the length in bytes.
    Buffer,
    /// 2D texture.
    Texture2d,
    /// 3D texture.
    Texture3d,
    /// 2D renderbuffer, a draw target that is never sampled.
    Renderbuffer,
}

/// Description of a GPU resource.
///
/// Dimensions are texels for textures and renderbuffers, and bytes for
/// buffers. The bridge carries tightly packed rows; it models no stride
/// alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceDesc {
    /// Resource kind.
    pub kind: ResourceKind,
    /// Width in texels, or byte length for a buffer.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Depth in texels.
    pub depth: u32,
    /// Pixel layout.
    pub format: GpuFormat,
    /// Mip level count, at least one.
    pub mip_levels: u32,
    /// Usage flags.
    pub usage: ResourceUsage,
}

impl ResourceDesc {
    /// Largest texture edge or renderbuffer dimension.
    pub const MAX_DIMENSION: u32 = 16384;
    /// Largest buffer length in bytes.
    pub const MAX_BUFFER_BYTES: u32 = 1 << 30;

    /// A linear buffer of `bytes` bytes.
    pub const fn buffer(bytes: u32, format: GpuFormat, usage: ResourceUsage) -> Self {
        Self {
            kind: ResourceKind::Buffer,
            width: bytes,
            height: 1,
            depth: 1,
            format,
            mip_levels: 1,
            usage,
        }
    }

    /// A 2D texture.
    pub const fn texture2d(
        width: u32,
        height: u32,
        format: GpuFormat,
        mip_levels: u32,
        usage: ResourceUsage,
    ) -> Self {
        Self {
            kind: ResourceKind::Texture2d,
            width,
            height,
            depth: 1,
            format,
            mip_levels,
            usage,
        }
    }

    /// A 3D texture.
    pub const fn texture3d(
        width: u32,
        height: u32,
        depth: u32,
        format: GpuFormat,
        mip_levels: u32,
        usage: ResourceUsage,
    ) -> Self {
        Self {
            kind: ResourceKind::Texture3d,
            width,
            height,
            depth,
            format,
            mip_levels,
            usage,
        }
    }

    /// A 2D renderbuffer.
    pub const fn renderbuffer(
        width: u32,
        height: u32,
        format: GpuFormat,
        usage: ResourceUsage,
    ) -> Self {
        Self {
            kind: ResourceKind::Renderbuffer,
            width,
            height,
            depth: 1,
            format,
            mip_levels: 1,
            usage,
        }
    }

    /// Checks the descriptor.
    ///
    /// Checks run in this order: zero dimensions, oversized dimensions,
    /// kind-specific layout, mip level count, then format support.
    pub fn validate(&self) -> Result<(), GpuError> {
        if self.width == 0 || self.height == 0 || self.depth == 0 {
            return Err(GpuError::ZeroDimension);
        }
        let limit = match self.kind {
            ResourceKind::Buffer => Self::MAX_BUFFER_BYTES,
            _ => Self::MAX_DIMENSION,
        };
        for dimension in [self.width, self.height, self.depth] {
            if dimension > limit {
                return Err(GpuError::DimensionTooLarge { dimension, limit });
            }
        }
        match self.kind {
            ResourceKind::Buffer if self.height != 1 || self.depth != 1 => {
                return Err(GpuError::InvalidLayout { kind: self.kind });
            }
            ResourceKind::Texture2d | ResourceKind::Renderbuffer if self.depth != 1 => {
                return Err(GpuError::InvalidLayout { kind: self.kind });
            }
            _ => {}
        }
        let max_mips = self.max_mip_levels();
        if self.mip_levels == 0 || self.mip_levels > max_mips {
            return Err(GpuError::InvalidMipLevels {
                levels: self.mip_levels,
                max: max_mips,
            });
        }
        if !self.format.is_supported() {
            return Err(GpuError::UnsupportedFormat(self.format));
        }
        Ok(())
    }

    /// Bytes the resource occupies.
    ///
    /// For a buffer this is `width`. For textures and renderbuffers it is the
    /// sum over mip levels of the level's texel count times the format's
    /// bytes per pixel. Returns zero when the format is unsupported.
    pub fn byte_size(&self) -> u64 {
        if self.kind == ResourceKind::Buffer {
            return u64::from(self.width);
        }
        let Some(bytes_per_pixel) = self.format.bytes_per_pixel() else {
            return 0;
        };
        let mut total = 0u64;
        for level in 0..self.mip_levels {
            let width = self.width.checked_shr(level).unwrap_or(0).max(1);
            let height = self.height.checked_shr(level).unwrap_or(0).max(1);
            let depth = self.depth.checked_shr(level).unwrap_or(0).max(1);
            total += u64::from(width)
                * u64::from(height)
                * u64::from(depth)
                * u64::from(bytes_per_pixel);
        }
        total
    }

    /// The largest valid mip level count for the dimensions and kind.
    fn max_mip_levels(&self) -> u32 {
        match self.kind {
            ResourceKind::Buffer | ResourceKind::Renderbuffer => 1,
            ResourceKind::Texture2d | ResourceKind::Texture3d => {
                32 - self.width.max(self.height).max(self.depth).leading_zeros()
            }
        }
    }
}

/// A rejected GPU bridge operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuError {
    /// A width, height, or depth is zero.
    ZeroDimension,
    /// A dimension exceeds the descriptor limit.
    DimensionTooLarge {
        /// The offending dimension.
        dimension: u32,
        /// The limit that applies to the resource kind.
        limit: u32,
    },
    /// The kind's shape rules are violated: a buffer is not one-dimensional,
    /// or a 2D resource has depth above one.
    InvalidLayout {
        /// The resource kind.
        kind: ResourceKind,
    },
    /// The mip level count is zero or above what the size allows.
    InvalidMipLevels {
        /// Requested levels.
        levels: u32,
        /// Maximum levels for the size.
        max: u32,
    },
    /// The format has no supported layout.
    UnsupportedFormat(GpuFormat),
    /// The allocation would exceed the table's byte budget.
    BudgetExceeded {
        /// Bytes requested.
        requested: u64,
        /// Bytes already charged.
        used: u64,
        /// The table budget.
        budget: u64,
    },
    /// No live resource has this ID.
    UnknownResource(ResourceId),
    /// The resource already has a backing store.
    AlreadyBacked(ResourceId),
    /// The resource has no backing store yet.
    NoBacking(ResourceId),
    /// The command needs a usage flag the resource does not declare.
    MissingUsage {
        /// The resource.
        id: ResourceId,
        /// The flag the command needs.
        required: ResourceUsage,
    },
    /// The resource kind cannot be a draw target.
    UnsupportedTarget {
        /// The resource.
        id: ResourceId,
        /// Its kind.
        kind: ResourceKind,
    },
    /// The transfer range lies outside the resource.
    TransferOutOfBounds {
        /// Byte offset of the transfer.
        offset: u64,
        /// Byte length of the transfer.
        size: u64,
        /// Byte length of the resource.
        len: u64,
    },
    /// The viewport has a zero dimension.
    InvalidViewport {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimension => f.write_str("resource dimension is zero"),
            Self::DimensionTooLarge { dimension, limit } => {
                write!(f, "dimension {dimension} exceeds limit {limit}")
            }
            Self::InvalidLayout { kind } => write!(f, "invalid {kind:?} resource layout"),
            Self::InvalidMipLevels { levels, max } => {
                write!(f, "mip level count {levels} exceeds {max}")
            }
            Self::UnsupportedFormat(format) => write!(f, "unsupported format {format:?}"),
            Self::BudgetExceeded {
                requested,
                used,
                budget,
            } => write!(
                f,
                "allocating {requested} bytes with {used} of {budget} used exceeds the budget"
            ),
            Self::UnknownResource(id) => write!(f, "unknown resource {}", id.raw()),
            Self::AlreadyBacked(id) => write!(f, "resource {} already has a backing", id.raw()),
            Self::NoBacking(id) => write!(f, "resource {} has no backing", id.raw()),
            Self::MissingUsage { id, required } => write!(
                f,
                "resource {} lacks usage flags {:#x}",
                id.raw(),
                required.bits()
            ),
            Self::UnsupportedTarget { id, kind } => write!(
                f,
                "resource {} of kind {kind:?} cannot be a draw target",
                id.raw()
            ),
            Self::TransferOutOfBounds { offset, size, len } => write!(
                f,
                "transfer {offset}+{size} is outside the {len}-byte resource"
            ),
            Self::InvalidViewport { width, height } => {
                write!(f, "invalid viewport {width}x{height}")
            }
        }
    }
}

impl std::error::Error for GpuError {}

/// Host storage attached to a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// Shared memory the app maps, for example an IOSurface.
    SharedMemory {
        /// Identifier the app maps to the shared allocation.
        handle: u64,
    },
    /// A CPU copy owned by the bridge.
    CpuCopy,
}

/// A live resource in a [`ResourceTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceEntry {
    /// Stable identifier.
    pub id: ResourceId,
    /// The descriptor the resource was created from.
    pub desc: ResourceDesc,
    /// Outstanding references. The table frees the resource at zero.
    pub refs: u32,
    /// Bytes charged against the table budget.
    pub byte_size: u64,
    /// Host storage, once attached.
    pub backing: Option<Backing>,
}

/// GPU resources with reference counts and byte accounting.
///
/// Every resource is charged against a fixed byte budget. [`Self::create`]
/// returns [`GpuError::BudgetExceeded`] instead of allocating when the budget
/// would be exceeded, so a guest cannot exhaust host memory.
#[derive(Debug)]
pub struct ResourceTable {
    budget: u64,
    used: u64,
    next_id: u64,
    entries: BTreeMap<ResourceId, ResourceEntry>,
}

impl ResourceTable {
    /// Creates an empty table with a byte budget.
    pub fn new(budget: u64) -> Self {
        Self {
            budget,
            used: 0,
            next_id: 0,
            entries: BTreeMap::new(),
        }
    }

    /// The byte budget.
    pub const fn budget(&self) -> u64 {
        self.budget
    }

    /// Bytes charged by live resources.
    pub const fn used_bytes(&self) -> u64 {
        self.used
    }

    /// Number of live resources.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no resource is live.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Creates a resource and returns its ID with one reference.
    ///
    /// The descriptor is validated first, then the byte budget is checked.
    /// An allocation that would exceed the budget fails with
    /// [`GpuError::BudgetExceeded`] and changes nothing.
    pub fn create(&mut self, desc: ResourceDesc) -> Result<ResourceId, GpuError> {
        desc.validate()?;
        let requested = desc.byte_size();
        let used = self.used;
        let fits = match used.checked_add(requested) {
            Some(total) => total <= self.budget,
            None => false,
        };
        if !fits {
            return Err(GpuError::BudgetExceeded {
                requested,
                used,
                budget: self.budget,
            });
        }
        let raw = self
            .next_id
            .checked_add(1)
            .expect("resource ID space exhausted");
        self.next_id = raw;
        let id = ResourceId(raw);
        self.used += requested;
        self.entries.insert(
            id,
            ResourceEntry {
                id,
                desc,
                refs: 1,
                byte_size: requested,
                backing: None,
            },
        );
        Ok(id)
    }

    /// Returns the live resource with this ID.
    pub fn lookup(&self, id: ResourceId) -> Option<&ResourceEntry> {
        self.entries.get(&id)
    }

    /// Adds a reference and returns the new count.
    pub fn retain(&mut self, id: ResourceId) -> Result<u32, GpuError> {
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or(GpuError::UnknownResource(id))?;
        entry.refs = entry.refs.checked_add(1).expect("reference count overflow");
        Ok(entry.refs)
    }

    /// Drops one reference and returns the remaining count.
    ///
    /// The resource is freed, and its bytes returned to the budget, when the
    /// count reaches zero. Unknown or already freed IDs fail with
    /// [`GpuError::UnknownResource`].
    pub fn destroy(&mut self, id: ResourceId) -> Result<u32, GpuError> {
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or(GpuError::UnknownResource(id))?;
        entry.refs -= 1;
        let remaining = entry.refs;
        if remaining == 0 {
            let entry = self.entries.remove(&id).expect("entry is live");
            self.used -= entry.byte_size;
        }
        Ok(remaining)
    }

    /// Frees every resource regardless of references.
    ///
    /// Returns the number of resources and bytes freed. Used by a backend
    /// reset, where the guest is gone and no reference can arrive later.
    fn clear(&mut self) -> (usize, u64) {
        let resources = self.entries.len();
        let bytes = self.used;
        self.entries.clear();
        self.used = 0;
        (resources, bytes)
    }

    fn entry_mut(&mut self, id: ResourceId) -> Result<&mut ResourceEntry, GpuError> {
        self.entries
            .get_mut(&id)
            .ok_or(GpuError::UnknownResource(id))
    }
}

// ---------------------------------------------------------------------------
// Command batching
// ---------------------------------------------------------------------------

/// Draw viewport in framebuffer pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewport {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Viewport {
    /// Creates a viewport.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Checks that both dimensions are nonzero.
    pub const fn validate(&self) -> Result<(), GpuError> {
        if self.width == 0 || self.height == 0 {
            return Err(GpuError::InvalidViewport {
                width: self.width,
                height: self.height,
            });
        }
        Ok(())
    }
}

/// One guest GPU command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Creates a resource.
    CreateResource {
        /// Resource description.
        desc: ResourceDesc,
    },
    /// Drops one reference to a resource; the last one frees it.
    DestroyResource {
        /// The resource.
        id: ResourceId,
    },
    /// Attaches host storage to a resource.
    AttachBacking {
        /// The resource.
        id: ResourceId,
        /// Host storage.
        backing: Backing,
    },
    /// Uploads bytes into a resource.
    TransferWrite {
        /// The resource.
        id: ResourceId,
        /// Byte offset.
        offset: u64,
        /// Bytes to write.
        data: Vec<u8>,
    },
    /// Downloads bytes from a resource, queuing a readback request.
    TransferRead {
        /// The resource.
        id: ResourceId,
        /// Byte offset.
        offset: u64,
        /// Byte length.
        size: u64,
    },
    /// Draws the current pipeline into a render target.
    Draw {
        /// The draw target.
        target: ResourceId,
    },
    /// Sets the viewport for later draws.
    SetViewport {
        /// The new viewport.
        viewport: Viewport,
    },
    /// Flushes dirty resources to the backend.
    Flush,
    /// Queues a readback of the whole resource.
    Readback {
        /// The resource.
        id: ResourceId,
    },
}

/// A batch of GPU commands submitted together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandBuffer {
    commands: Vec<Command>,
}

impl CommandBuffer {
    /// Creates an empty batch.
    pub const fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    /// Appends a command.
    pub fn push(&mut self, command: Command) {
        self.commands.push(command);
    }

    /// Number of commands.
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// Whether the batch is empty.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

impl FromIterator<Command> for CommandBuffer {
    fn from_iter<I: IntoIterator<Item = Command>>(iter: I) -> Self {
        Self {
            commands: iter.into_iter().collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Frame and readback handoff
// ---------------------------------------------------------------------------

/// A damaged rectangle of a resource, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DamageRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// A request for the app to read resource contents back to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadbackRequest {
    /// Monotonic request identifier, unique for the bridge's lifetime.
    pub sequence: u64,
    /// Resource to read.
    pub resource: ResourceId,
    /// Byte offset.
    pub offset: u64,
    /// Byte length.
    pub size: u64,
    /// The resource's backing store at request time.
    pub backing: Backing,
}

/// What a submitted batch did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubmitReport {
    /// Commands executed.
    pub executed: usize,
    /// Resources created, in command order.
    pub created: Vec<ResourceId>,
    /// Resources freed, in command order.
    pub destroyed: Vec<ResourceId>,
    /// Bytes uploaded by transfer writes.
    pub bytes_written: u64,
    /// Resources flushed to the backend.
    pub flushed: u64,
}

/// The handoff produced by [`GpuBridge::submit_frame`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameOutput {
    /// What the submitted batch did.
    pub report: SubmitReport,
    /// Damage grouped by resource.
    pub damage: BTreeMap<ResourceId, Vec<DamageRect>>,
    /// Readback requests, in command order.
    pub readbacks: Vec<ReadbackRequest>,
}

/// What [`GpuBridge::reset`] freed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResetSummary {
    /// Resources freed.
    pub resources: usize,
    /// Bytes returned to the budget.
    pub bytes: u64,
    /// Queued commands discarded.
    pub commands: usize,
    /// Damage rectangles discarded.
    pub damage: usize,
    /// Readback requests discarded.
    pub readbacks: usize,
    /// Whether a viewport was set.
    pub viewport: bool,
}

/// Host-side model of the guest GPU path.
///
/// Commands enter through [`Self::enqueue`]; [`Self::submit`] executes them in
/// order against the resource table. Damage and readback requests accumulate
/// until [`Self::submit_frame`] hands them to the app. [`Self::reset`] clears
/// everything for a guest reset.
#[derive(Debug)]
pub struct GpuBridge {
    backend: GpuBackend,
    table: ResourceTable,
    queued: VecDeque<Command>,
    viewport: Option<Viewport>,
    dirty: BTreeSet<ResourceId>,
    damage: BTreeMap<ResourceId, Vec<DamageRect>>,
    readbacks: VecDeque<ReadbackRequest>,
    next_readback: u64,
}

impl GpuBridge {
    /// Creates a bridge for a backend with a resource byte budget.
    pub fn new(backend: GpuBackend, budget: u64) -> Self {
        Self {
            backend,
            table: ResourceTable::new(budget),
            queued: VecDeque::new(),
            viewport: None,
            dirty: BTreeSet::new(),
            damage: BTreeMap::new(),
            readbacks: VecDeque::new(),
            next_readback: 0,
        }
    }

    /// Creates a bridge for the preferred backend of a probe result.
    pub fn from_capabilities(capabilities: &Capabilities, budget: u64) -> Self {
        Self::new(capabilities.preferred, budget)
    }

    /// The selected backend.
    pub const fn backend(&self) -> GpuBackend {
        self.backend
    }

    /// The resource table.
    pub const fn table(&self) -> &ResourceTable {
        &self.table
    }

    /// The current viewport, if a draw set one.
    pub const fn viewport(&self) -> Option<Viewport> {
        self.viewport
    }

    /// Number of queued commands.
    pub fn queued(&self) -> usize {
        self.queued.len()
    }

    /// Queues a batch for the next submit.
    pub fn enqueue(&mut self, buffer: CommandBuffer) {
        self.queued.extend(buffer.commands);
    }

    /// Executes the queued commands in order.
    ///
    /// On error the commands before the failing one stay applied, the rest
    /// of the queue is discarded, and the error is returned.
    pub fn submit(&mut self) -> Result<SubmitReport, GpuError> {
        let mut report = SubmitReport::default();
        while let Some(command) = self.queued.pop_front() {
            match self.execute(command, &mut report) {
                Ok(()) => report.executed += 1,
                Err(error) => {
                    self.queued.clear();
                    return Err(error);
                }
            }
        }
        Ok(report)
    }

    /// Executes the queue and hands the frame to the app.
    ///
    /// Submits the queued commands, then drains the damage rectangles and
    /// readback requests accumulated since the last frame. On error nothing
    /// is drained.
    pub fn submit_frame(&mut self) -> Result<FrameOutput, GpuError> {
        let report = self.submit()?;
        let damage = std::mem::take(&mut self.damage);
        let readbacks = self.readbacks.drain(..).collect();
        Ok(FrameOutput {
            report,
            damage,
            readbacks,
        })
    }

    /// Resets the backend for a guest reset.
    ///
    /// Frees every resource regardless of references, discards queued
    /// commands, damage, readback requests, and the viewport, and returns
    /// what was dropped. Resource IDs stay monotonic across resets.
    pub fn reset(&mut self) -> ResetSummary {
        let (resources, bytes) = self.table.clear();
        let summary = ResetSummary {
            resources,
            bytes,
            commands: self.queued.len(),
            damage: self.damage.values().map(Vec::len).sum(),
            readbacks: self.readbacks.len(),
            viewport: self.viewport.is_some(),
        };
        self.queued.clear();
        self.dirty.clear();
        self.damage.clear();
        self.readbacks.clear();
        self.viewport = None;
        summary
    }

    fn execute(&mut self, command: Command, report: &mut SubmitReport) -> Result<(), GpuError> {
        match command {
            Command::CreateResource { desc } => {
                let id = self.table.create(desc)?;
                report.created.push(id);
            }
            Command::DestroyResource { id } => {
                if self.table.destroy(id)? == 0 {
                    report.destroyed.push(id);
                }
            }
            Command::AttachBacking { id, backing } => {
                let entry = self.table.entry_mut(id)?;
                if entry.backing.is_some() {
                    return Err(GpuError::AlreadyBacked(id));
                }
                entry.backing = Some(backing);
            }
            Command::TransferWrite { id, offset, data } => {
                let size = data.len() as u64;
                let entry = self.table.entry_mut(id)?;
                require_usage(entry, ResourceUsage::TRANSFER_DST)?;
                check_bounds(entry, offset, size)?;
                report.bytes_written += size;
                self.dirty.insert(id);
            }
            Command::TransferRead { id, offset, size } => {
                let backing = {
                    let entry = self.table.entry_mut(id)?;
                    require_usage(entry, ResourceUsage::TRANSFER_SRC)?;
                    let backing = entry.backing.ok_or(GpuError::NoBacking(id))?;
                    check_bounds(entry, offset, size)?;
                    backing
                };
                self.queue_readback(id, offset, size, backing);
            }
            Command::Draw { target } => {
                let viewport = self.viewport;
                let rect = {
                    let entry = self.table.entry_mut(target)?;
                    if entry.desc.kind == ResourceKind::Buffer {
                        return Err(GpuError::UnsupportedTarget {
                            id: target,
                            kind: entry.desc.kind,
                        });
                    }
                    require_usage(entry, ResourceUsage::RENDER_TARGET)?;
                    if entry.backing.is_none() {
                        return Err(GpuError::NoBacking(target));
                    }
                    match viewport {
                        Some(viewport) => {
                            clip_viewport(viewport, entry.desc.width, entry.desc.height)
                        }
                        None => Some(DamageRect {
                            x: 0,
                            y: 0,
                            width: entry.desc.width,
                            height: entry.desc.height,
                        }),
                    }
                };
                if let Some(rect) = rect {
                    self.damage.entry(target).or_default().push(rect);
                    self.dirty.insert(target);
                }
            }
            Command::SetViewport { viewport } => {
                viewport.validate()?;
                self.viewport = Some(viewport);
            }
            Command::Flush => {
                report.flushed += self.dirty.len() as u64;
                self.dirty.clear();
            }
            Command::Readback { id } => {
                let (size, backing) = {
                    let entry = self.table.entry_mut(id)?;
                    require_usage(entry, ResourceUsage::TRANSFER_SRC)?;
                    let backing = entry.backing.ok_or(GpuError::NoBacking(id))?;
                    (entry.byte_size, backing)
                };
                self.queue_readback(id, 0, size, backing);
            }
        }
        Ok(())
    }

    fn queue_readback(&mut self, resource: ResourceId, offset: u64, size: u64, backing: Backing) {
        self.next_readback += 1;
        self.readbacks.push_back(ReadbackRequest {
            sequence: self.next_readback,
            resource,
            offset,
            size,
            backing,
        });
    }
}

fn require_usage(entry: &ResourceEntry, required: ResourceUsage) -> Result<(), GpuError> {
    if entry.desc.usage.contains(required) {
        Ok(())
    } else {
        Err(GpuError::MissingUsage {
            id: entry.id,
            required,
        })
    }
}

fn check_bounds(entry: &ResourceEntry, offset: u64, size: u64) -> Result<(), GpuError> {
    let len = entry.byte_size;
    match offset.checked_add(size) {
        Some(end) if end <= len => Ok(()),
        _ => Err(GpuError::TransferOutOfBounds { offset, size, len }),
    }
}

/// Intersects a viewport with a target, returning `None` when nothing is
/// visible.
fn clip_viewport(viewport: Viewport, width: u32, height: u32) -> Option<DamageRect> {
    let left = i64::from(viewport.x).max(0);
    let top = i64::from(viewport.y).max(0);
    let right = (i64::from(viewport.x) + i64::from(viewport.width)).min(i64::from(width));
    let bottom = (i64::from(viewport.y) + i64::from(viewport.height)).min(i64::from(height));
    if right <= left || bottom <= top {
        return None;
    }
    Some(DamageRect {
        x: left as u32,
        y: top as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(commands: impl IntoIterator<Item = Command>) -> CommandBuffer {
        commands.into_iter().collect()
    }

    fn create(bridge: &mut GpuBridge, desc: ResourceDesc) -> ResourceId {
        bridge.enqueue(batch([Command::CreateResource { desc }]));
        bridge.submit().unwrap().created[0]
    }

    fn attach(bridge: &mut GpuBridge, id: ResourceId, backing: Backing) {
        bridge.enqueue(batch([Command::AttachBacking { id, backing }]));
        bridge.submit().unwrap();
    }

    #[test]
    fn capability_probe_orders_backends() {
        let all = CapabilityProbe::new(HostFeatures::all()).probe();
        assert_eq!(all.preferred, GpuBackend::VirGl);
        assert_eq!(
            all.fallbacks,
            vec![GpuBackend::Venus, GpuBackend::Software]
        );
        assert_eq!(
            all.order(),
            vec![
                GpuBackend::VirGl,
                GpuBackend::Venus,
                GpuBackend::Software
            ]
        );

        // Without ANGLE, VirGL drops out and Venus takes over.
        let venus = CapabilityProbe::new(HostFeatures {
            angle_metal: false,
            ..HostFeatures::all()
        })
        .probe();
        assert_eq!(venus.preferred, GpuBackend::Venus);
        assert_eq!(venus.fallbacks, vec![GpuBackend::Software]);

        // Venus also needs MoltenVK and the Venus build of virglrenderer.
        let no_molten = CapabilityProbe::new(HostFeatures {
            molten_vk: false,
            ..HostFeatures::all()
        })
        .probe();
        assert_eq!(no_molten.preferred, GpuBackend::VirGl);
        assert_eq!(no_molten.fallbacks, vec![GpuBackend::Software]);

        let no_virglrenderer = CapabilityProbe::new(HostFeatures {
            virglrenderer: false,
            ..HostFeatures::all()
        })
        .probe();
        assert_eq!(no_virglrenderer.preferred, GpuBackend::Software);
        assert!(no_virglrenderer.fallbacks.is_empty());
    }

    #[test]
    fn software_fallback_is_always_available() {
        // Even with no host feature, including no llvmpipe, the probe yields
        // a backend.
        for features in [
            HostFeatures::none(),
            HostFeatures {
                llvmpipe: true,
                ..HostFeatures::none()
            },
        ] {
            let capabilities = CapabilityProbe::new(features).probe();
            assert_eq!(capabilities.preferred, GpuBackend::Software);
            assert!(capabilities.fallbacks.is_empty());
        }

        // Hardware paths still end in software.
        let capabilities = CapabilityProbe::new(HostFeatures::all()).probe();
        assert_eq!(capabilities.order().last(), Some(&GpuBackend::Software));
    }

    #[test]
    fn resource_descriptors_are_validated() {
        let usage = ResourceUsage::RENDER_TARGET | ResourceUsage::TRANSFER_SRC;
        let valid = ResourceDesc::texture2d(2, 2, GpuFormat::Rgba8Unorm, 1, usage);
        assert_eq!(valid.validate(), Ok(()));
        assert_eq!(valid.byte_size(), 16);

        let mipmapped = ResourceDesc::texture2d(2, 2, GpuFormat::Rgba8Unorm, 2, usage);
        assert_eq!(mipmapped.validate(), Ok(()));
        assert_eq!(mipmapped.byte_size(), 16 + 4);

        let volume = ResourceDesc::texture3d(4, 4, 4, GpuFormat::Rgba8Unorm, 3, usage);
        assert_eq!(volume.validate(), Ok(()));
        assert_eq!(volume.byte_size(), 256 + 32 + 4);

        assert_eq!(
            ResourceDesc::texture2d(0, 2, GpuFormat::Rgba8Unorm, 1, usage).validate(),
            Err(GpuError::ZeroDimension)
        );
        assert_eq!(
            ResourceDesc::texture2d(2, 2, GpuFormat::Rgba8Unorm, 0, usage).validate(),
            Err(GpuError::InvalidMipLevels { levels: 0, max: 2 })
        );
        assert_eq!(
            ResourceDesc::texture2d(2, 2, GpuFormat::Rgba8Unorm, 3, usage).validate(),
            Err(GpuError::InvalidMipLevels { levels: 3, max: 2 })
        );
        assert_eq!(
            ResourceDesc::texture2d(
                ResourceDesc::MAX_DIMENSION + 1,
                1,
                GpuFormat::Rgba8Unorm,
                1,
                usage
            )
            .validate(),
            Err(GpuError::DimensionTooLarge {
                dimension: ResourceDesc::MAX_DIMENSION + 1,
                limit: ResourceDesc::MAX_DIMENSION,
            })
        );
        assert_eq!(
            ResourceDesc::texture2d(2, 2, GpuFormat::Astc4x4, 1, usage).validate(),
            Err(GpuError::UnsupportedFormat(GpuFormat::Astc4x4))
        );
        assert_eq!(
            ResourceDesc::buffer(16, GpuFormat::R8Unorm, usage).validate(),
            Ok(())
        );

        // A buffer is one-dimensional with a single mip level.
        let mut buffer = ResourceDesc::buffer(16, GpuFormat::R8Unorm, usage);
        buffer.height = 2;
        assert_eq!(
            buffer.validate(),
            Err(GpuError::InvalidLayout {
                kind: ResourceKind::Buffer
            })
        );

        // A 2D texture is a single layer.
        let mut layered = ResourceDesc::texture2d(4, 4, GpuFormat::Rgba8Unorm, 1, usage);
        layered.depth = 2;
        assert_eq!(
            layered.validate(),
            Err(GpuError::InvalidLayout {
                kind: ResourceKind::Texture2d
            })
        );
    }

    #[test]
    fn resource_table_tracks_references_and_bytes() {
        let desc = ResourceDesc::texture2d(4, 4, GpuFormat::Rgba8Unorm, 1, ResourceUsage::SAMPLED);
        let mut table = ResourceTable::new(1024);
        assert!(table.is_empty());

        let id = table.create(desc).unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(table.used_bytes(), 64);
        assert_eq!(table.budget(), 1024);
        assert_eq!(table.lookup(id).unwrap().refs, 1);

        assert_eq!(table.retain(id).unwrap(), 2);
        assert_eq!(table.destroy(id).unwrap(), 1);
        assert!(table.lookup(id).is_some());
        assert_eq!(table.used_bytes(), 64);

        assert_eq!(table.destroy(id).unwrap(), 0);
        assert!(table.lookup(id).is_none());
        assert_eq!(table.used_bytes(), 0);
        assert_eq!(table.destroy(id), Err(GpuError::UnknownResource(id)));
        assert_eq!(table.retain(id), Err(GpuError::UnknownResource(id)));

        // IDs are never reused.
        let next = table.create(desc).unwrap();
        assert_ne!(next, id);
    }

    #[test]
    fn budget_exceeded_prevents_allocation() {
        let small = ResourceDesc::texture2d(2, 2, GpuFormat::Rgba8Unorm, 1, ResourceUsage::SAMPLED);
        let mut table = ResourceTable::new(20);
        let first = table.create(small).unwrap();
        assert_eq!(
            table.create(small),
            Err(GpuError::BudgetExceeded {
                requested: 16,
                used: 16,
                budget: 20,
            })
        );
        assert_eq!(table.len(), 1);

        table.destroy(first).unwrap();
        assert_eq!(table.used_bytes(), 0);
        table.create(small).unwrap();

        // Exactly the budget fits.
        let mut exact = ResourceTable::new(16);
        exact.create(small).unwrap();
        assert_eq!(exact.used_bytes(), 16);
    }

    #[test]
    fn command_submission_reports_typed_errors() {
        let mut bridge = GpuBridge::new(GpuBackend::Software, 1 << 20);
        let ghost = ResourceId::from_raw(99);

        bridge.enqueue(batch([Command::DestroyResource { id: ghost }]));
        assert_eq!(bridge.submit(), Err(GpuError::UnknownResource(ghost)));
        assert_eq!(bridge.queued(), 0);

        // A descriptor is validated when the command runs.
        bridge.enqueue(batch([Command::CreateResource {
            desc: ResourceDesc::texture2d(0, 4, GpuFormat::Rgba8Unorm, 1, ResourceUsage::SAMPLED),
        }]));
        assert_eq!(bridge.submit(), Err(GpuError::ZeroDimension));

        let desc = ResourceDesc::texture2d(
            8,
            8,
            GpuFormat::Rgba8Unorm,
            1,
            ResourceUsage::RENDER_TARGET
                | ResourceUsage::TRANSFER_SRC
                | ResourceUsage::TRANSFER_DST,
        );
        let target = create(&mut bridge, desc);

        // Backing attaches once; the first attach stays applied when the
        // second fails.
        bridge.enqueue(batch([
            Command::AttachBacking {
                id: target,
                backing: Backing::SharedMemory { handle: 7 },
            },
            Command::AttachBacking {
                id: target,
                backing: Backing::CpuCopy,
            },
        ]));
        assert_eq!(bridge.submit(), Err(GpuError::AlreadyBacked(target)));
        assert_eq!(
            bridge.table().lookup(target).unwrap().backing,
            Some(Backing::SharedMemory { handle: 7 })
        );

        // A draw needs backing.
        let bare = create(
            &mut bridge,
            ResourceDesc::texture2d(
                4,
                4,
                GpuFormat::Rgba8Unorm,
                1,
                ResourceUsage::RENDER_TARGET,
            ),
        );
        bridge.enqueue(batch([Command::Draw { target: bare }]));
        assert_eq!(bridge.submit(), Err(GpuError::NoBacking(bare)));

        // A buffer is never a draw target.
        let buffer = create(
            &mut bridge,
            ResourceDesc::buffer(64, GpuFormat::R8Unorm, ResourceUsage::RENDER_TARGET),
        );
        attach(&mut bridge, buffer, Backing::CpuCopy);
        bridge.enqueue(batch([Command::Draw { target: buffer }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::UnsupportedTarget {
                id: buffer,
                kind: ResourceKind::Buffer,
            })
        );

        // A draw target needs RENDER_TARGET usage.
        let sampled = create(
            &mut bridge,
            ResourceDesc::texture2d(4, 4, GpuFormat::Rgba8Unorm, 1, ResourceUsage::SAMPLED),
        );
        attach(&mut bridge, sampled, Backing::CpuCopy);
        bridge.enqueue(batch([Command::Draw { target: sampled }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::MissingUsage {
                id: sampled,
                required: ResourceUsage::RENDER_TARGET,
            })
        );

        // A transfer write needs TRANSFER_DST usage.
        bridge.enqueue(batch([Command::TransferWrite {
            id: sampled,
            offset: 0,
            data: vec![0; 4],
        }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::MissingUsage {
                id: sampled,
                required: ResourceUsage::TRANSFER_DST,
            })
        );

        // A viewport must have a nonzero size.
        bridge.enqueue(batch([Command::SetViewport {
            viewport: Viewport::new(0, 0, 0, 10),
        }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::InvalidViewport {
                width: 0,
                height: 10,
            })
        );
        assert_eq!(bridge.viewport(), None);
    }

    #[test]
    fn transfers_validate_bounds() {
        let mut bridge = GpuBridge::new(GpuBackend::Software, 1 << 20);
        let desc = ResourceDesc::buffer(
            16,
            GpuFormat::R8Unorm,
            ResourceUsage::TRANSFER_SRC | ResourceUsage::TRANSFER_DST,
        );
        let id = create(&mut bridge, desc);

        bridge.enqueue(batch([Command::TransferWrite {
            id,
            offset: 8,
            data: vec![0; 8],
        }]));
        assert_eq!(bridge.submit().unwrap().bytes_written, 8);

        bridge.enqueue(batch([Command::TransferWrite {
            id,
            offset: 8,
            data: vec![0; 9],
        }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::TransferOutOfBounds {
                offset: 8,
                size: 9,
                len: 16,
            })
        );

        // Overflowing offsets are out of bounds, not a panic.
        bridge.enqueue(batch([Command::TransferWrite {
            id,
            offset: u64::MAX,
            data: vec![0; 1],
        }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::TransferOutOfBounds {
                offset: u64::MAX,
                size: 1,
                len: 16,
            })
        );

        // Reads need backing.
        bridge.enqueue(batch([Command::TransferRead {
            id,
            offset: 0,
            size: 4,
        }]));
        assert_eq!(bridge.submit(), Err(GpuError::NoBacking(id)));

        // Reads stay in bounds too.
        attach(&mut bridge, id, Backing::CpuCopy);
        bridge.enqueue(batch([Command::TransferRead {
            id,
            offset: 12,
            size: 8,
        }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::TransferOutOfBounds {
                offset: 12,
                size: 8,
                len: 16,
            })
        );

        // A texture's bounds come from its dimensions.
        let texture = create(
            &mut bridge,
            ResourceDesc::texture2d(
                4,
                4,
                GpuFormat::Rgba8Unorm,
                1,
                ResourceUsage::TRANSFER_DST,
            ),
        );
        bridge.enqueue(batch([Command::TransferWrite {
            id: texture,
            offset: 64,
            data: vec![0; 1],
        }]));
        assert_eq!(
            bridge.submit(),
            Err(GpuError::TransferOutOfBounds {
                offset: 64,
                size: 1,
                len: 64,
            })
        );
    }

    #[test]
    fn frames_carry_damage_and_readbacks() {
        let capabilities = CapabilityProbe::new(HostFeatures::all()).probe();
        let mut bridge = GpuBridge::from_capabilities(&capabilities, 1 << 20);
        assert_eq!(bridge.backend(), GpuBackend::VirGl);

        let desc = ResourceDesc::texture2d(
            100,
            50,
            GpuFormat::Rgba8Unorm,
            1,
            ResourceUsage::RENDER_TARGET | ResourceUsage::TRANSFER_SRC,
        );
        let target = create(&mut bridge, desc);

        bridge.enqueue(batch([
            Command::AttachBacking {
                id: target,
                backing: Backing::SharedMemory { handle: 3 },
            },
            Command::SetViewport {
                viewport: Viewport::new(-10, 20, 50, 100),
            },
            Command::Draw { target },
            Command::Draw { target },
            Command::Readback { id: target },
        ]));
        let frame = bridge.submit_frame().unwrap();
        assert_eq!(frame.report.executed, 5);

        // The viewport clips to the 100x50 target.
        let clipped = DamageRect {
            x: 0,
            y: 20,
            width: 40,
            height: 30,
        };
        assert_eq!(
            frame.damage.get(&target).unwrap(),
            &vec![clipped, clipped]
        );
        assert_eq!(frame.readbacks.len(), 1);
        let readback = frame.readbacks[0];
        assert_eq!(readback.sequence, 1);
        assert_eq!(readback.resource, target);
        assert_eq!(readback.offset, 0);
        assert_eq!(readback.size, 100 * 50 * 4);
        assert_eq!(readback.backing, Backing::SharedMemory { handle: 3 });

        // The next frame is empty, and sequences stay monotonic.
        let frame = bridge.submit_frame().unwrap();
        assert!(frame.damage.is_empty());
        assert!(frame.readbacks.is_empty());

        // A draw fully outside the target clips to nothing.
        bridge.enqueue(batch([
            Command::SetViewport {
                viewport: Viewport::new(200, 200, 10, 10),
            },
            Command::Draw { target },
        ]));
        let frame = bridge.submit_frame().unwrap();
        assert!(frame.damage.is_empty());

        bridge.enqueue(batch([Command::Readback { id: target }]));
        let frame = bridge.submit_frame().unwrap();
        assert_eq!(frame.readbacks[0].sequence, 2);
    }

    #[test]
    fn flush_reports_dirty_resources() {
        let mut bridge = GpuBridge::new(GpuBackend::Software, 1 << 20);
        let id = create(
            &mut bridge,
            ResourceDesc::buffer(
                8,
                GpuFormat::R8Unorm,
                ResourceUsage::TRANSFER_DST | ResourceUsage::RENDER_TARGET,
            ),
        );
        bridge.enqueue(batch([Command::TransferWrite {
            id,
            offset: 0,
            data: vec![1; 8],
        }]));
        bridge.submit().unwrap();

        bridge.enqueue(batch([Command::Flush]));
        assert_eq!(bridge.submit().unwrap().flushed, 1);

        // Nothing is dirty after the flush.
        bridge.enqueue(batch([Command::Flush]));
        assert_eq!(bridge.submit().unwrap().flushed, 0);
    }

    #[test]
    fn reset_clears_backend_state() {
        let mut bridge = GpuBridge::new(GpuBackend::Venus, 1 << 20);
        let desc = ResourceDesc::texture2d(
            4,
            4,
            GpuFormat::Rgba8Unorm,
            1,
            ResourceUsage::RENDER_TARGET | ResourceUsage::TRANSFER_SRC,
        );
        let id = create(&mut bridge, desc);

        bridge.enqueue(batch([
            Command::AttachBacking {
                id,
                backing: Backing::CpuCopy,
            },
            Command::SetViewport {
                viewport: Viewport::new(0, 0, 4, 4),
            },
            Command::Draw { target: id },
            Command::Readback { id },
        ]));
        bridge.submit().unwrap();

        // Leave a second batch queued for the reset to discard.
        bridge.enqueue(batch([
            Command::Flush,
            Command::DestroyResource { id },
        ]));

        let summary = bridge.reset();
        assert_eq!(summary.resources, 1);
        assert_eq!(summary.bytes, 64);
        assert_eq!(summary.commands, 2);
        assert_eq!(summary.damage, 1);
        assert_eq!(summary.readbacks, 1);
        assert!(summary.viewport);
        assert!(bridge.table().is_empty());
        assert_eq!(bridge.table().used_bytes(), 0);
        assert_eq!(bridge.queued(), 0);
        assert_eq!(bridge.viewport(), None);

        // The next frame after a reset is empty.
        let frame = bridge.submit_frame().unwrap();
        assert!(frame.damage.is_empty());
        assert!(frame.readbacks.is_empty());

        // IDs keep increasing across the reset.
        let next = create(&mut bridge, desc);
        assert!(next.raw() > id.raw());
    }
}
