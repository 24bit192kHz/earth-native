//! Maps on their way into the graphics memory while the picture moves. A
//! world's map is 45 to 135 MB: handed over whole it holds the thread that
//! draws for several frames, just as a flight sets out. So it goes in pieces,
//! one a frame, and nobody waits for them.
use super::*;
use crate::packed_file::Contents;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};

/// What a frame hands over at most.
const PIECE_BYTES: u64 = 8 << 20;
/// Pieces under way at once; with more, the graphics card is behind.
const UNDER_WAY: usize = 3;

/// Part of a texture's payload and where it goes.
struct Piece {
    texture: usize,
    bytes: std::ops::Range<usize>,
    regions: Vec<vk::BufferImageCopy>,
    mip_levels: u32,
    first: bool,
    last: bool,
}

/// A piece the graphics card may still be reading.
struct Sent {
    staging: StagingBuffer,
    commands: vk::CommandBuffer,
    fence: vk::Fence,
}

/// The pieces under way.
#[derive(Default)]
pub(super) struct Courier {
    sent: Vec<Sent>,
}

/// A body's map files, read and unpacked: its albedo, its relief and (the
/// Moon) its heights.
type Files = [Option<Contents>; 3];
/// The same in VRAM.
pub(super) type Textures = [Option<PinnedBgraTexture>; 3];

/// A body's maps on their way: first their files are read, on a thread of
/// their own, then they go in piece by piece.
#[derive(Default)]
pub(super) struct Fetch {
    reading: Option<Receiver<Files>>,
    arriving: Option<Arriving>,
}

struct Arriving {
    files: Files,
    textures: Textures,
    pieces: VecDeque<Piece>,
}

/// A texture to bring: its file and layout, the format raw pixels are read
/// in, and its name.
pub(super) type Source<'a> = (&'a PreviewTexture, vk::Format, &'a str);

/// The files, whole and in memory (they are packed, or on a disk that may be
/// slow): not for the thread that draws.
fn read(files: [Option<(std::path::PathBuf, u64)>; 3]) -> Files {
    files.map(|file| {
        let (path, bytes) = file?;
        match crate::packed_file::PackedFile::open(&path).and_then(|file| file.contents(bytes)) {
            Ok(contents) => {
                // A plain file is mapped: touch it, so that it is read now.
                std::hint::black_box(contents.iter().step_by(4096).fold(0u8, |sum, byte| sum ^ byte));
                Some(contents)
            }
            Err(error) => {
                eprintln!("earth-native: {}: {error}", path.display());
                None
            }
        }
    })
}

fn paths(sources: [Option<Source>; 3]) -> [Option<(std::path::PathBuf, u64)>; 3] {
    sources.map(|source| source.map(|(texture, ..)| (texture.payload_path().to_path_buf(), texture.payload_bytes())))
}

impl Fetch {
    /// One frame's share of the way; `now`: all of it, however long it takes.
    /// The textures once they are there (what is submitted from then on finds
    /// them whole).
    pub(super) fn step(
        &mut self,
        device: &Device,
        resources: &StarTextureResources,
        courier: &mut Courier,
        sources: [Option<Source>; 3],
        now: bool,
    ) -> RendererResult<Option<Textures>> {
        if self.arriving.is_none() {
            if !now && self.reading.is_none() {
                let (sender, receiver) = std::sync::mpsc::channel();
                let files = paths(sources);
                let thread = std::thread::Builder::new().name("body-maps".into()).spawn(move || { let _ = sender.send(read(files)); });
                self.reading = thread.is_ok().then_some(receiver);
            }
            // (A thread that ended without an answer left none.)
            let files = match self.reading.take() {
                Some(reading) if now => reading.recv().ok(),
                Some(reading) => match reading.try_recv() {
                    Err(TryRecvError::Empty) => {
                        self.reading = Some(reading);
                        return Ok(None);
                    }
                    files => files.ok(),
                },
                None => None,
            };
            self.arriving = Some(Arriving::begin(device, resources, sources, files.unwrap_or_else(|| read(paths(sources))))?);
        }
        let Some(arriving) = &mut self.arriving else { return Ok(None) };
        if !arriving.send(device, resources, courier, now)? {
            return Ok(None);
        }
        Ok(self.arriving.take().map(|arrived| arrived.textures))
    }

    /// Not wanted after all.
    pub(super) fn give_up(self, device: &Device, resources: &StarTextureResources) {
        let Some(arriving) = self.arriving else { return };
        unsafe {
            let _ = device.queue_wait_idle(resources.queue);
            for texture in arriving.textures.iter().flatten() {
                texture.destroy(device);
            }
        }
    }
}

/// The payload of a block-compressed texture cut into pieces of whole block rows.
fn cut(texture: usize, block_bytes: u64, mips: &[StarPanoramaMip], limit: u64) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    for (level, mip) in mips.iter().enumerate() {
        let row_bytes = u64::from(mip.width.div_ceil(4)) * block_bytes;
        let rows = mip.height.div_ceil(4);
        let mut row = 0;
        while row < rows {
            let start = mip.byte_offset + u64::from(row) * row_bytes;
            let mut room = pieces.last().filter(|piece| piece.bytes.end as u64 == start)
                .map_or(0, |piece| limit.saturating_sub(piece.bytes.len() as u64) / row_bytes);
            if room == 0 {
                room = (limit / row_bytes).max(1);
                pieces.push(Piece {
                    texture,
                    bytes: start as usize..start as usize,
                    regions: Vec::new(),
                    mip_levels: mips.len() as u32,
                    first: false,
                    last: false,
                });
            }
            let Some(piece) = pieces.last_mut() else { break };
            let taken = u64::from(rows - row).min(room) as u32;
            let top = row * 4;
            piece.regions.push(vk::BufferImageCopy::default()
                .buffer_offset(start - piece.bytes.start as u64)
                .image_subresource(vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(level as u32).layer_count(1))
                .image_offset(vk::Offset3D { x: 0, y: top as i32, z: 0 })
                .image_extent(vk::Extent3D { width: mip.width, height: (taken * 4).min(mip.height - top), depth: 1 }));
            piece.bytes.end = (start + u64::from(taken) * row_bytes) as usize;
            row += taken;
        }
    }
    if let Some(piece) = pieces.first_mut() {
        piece.first = true;
    }
    if let Some(piece) = pieces.last_mut() {
        piece.last = true;
    }
    pieces
}

impl Arriving {
    /// The textures made, empty, and their files cut up. The first texture
    /// (the colours) must come; without another the body is only smoother.
    fn begin(
        device: &Device,
        resources: &StarTextureResources,
        sources: [Option<Source>; 3],
        files: Files,
    ) -> RendererResult<Self> {
        let mut arriving = Self { files, textures: [None, None, None], pieces: VecDeque::new() };
        for (index, source) in sources.into_iter().enumerate() {
            let (Some((preview, bgra_format, label)), Some(bytes)) = (source, &arriving.files[index]) else { continue };
            let made = match preview.block_format().filter(|_| !preview.mips().is_empty()) {
                Some(block) => PinnedBgraTexture::preview_format(bgra_format, preview, label).and_then(|format| {
                    let (width, height) = preview.extent();
                    PinnedBgraTexture::create_empty(device, resources, format, vk::SamplerAddressMode::CLAMP_TO_EDGE,
                        width, height, preview.mips().len() as u32, false, label)
                }).map(|texture| (texture, cut(index, block.bytes_per_block(), preview.mips(), PIECE_BYTES))),
                // Raw pixels: a few MB, whose smaller levels are made on the card.
                None => PinnedBgraTexture::create_from_preview(device, resources, bgra_format,
                    vk::SamplerAddressMode::CLAMP_TO_EDGE, preview, bytes, label).map(|texture| (texture, Vec::new())),
            };
            match made {
                Ok((texture, pieces)) if pieces.last().is_none_or(|piece| piece.bytes.end <= bytes.len()) => {
                    arriving.textures[index] = Some(texture);
                    arriving.pieces.extend(pieces);
                }
                Ok((texture, _)) => {
                    unsafe { texture.destroy(device) };
                    eprintln!("earth-native: {label}: the file is too short");
                }
                Err(error) if index == 0 => return Err(error),
                Err(error) => eprintln!("earth-native: {label} unavailable ({error}); the ground stays smooth"),
            }
        }
        Ok(arriving)
    }

    /// Sends the next piece, or with `all` every one left. True once none is
    /// left.
    fn send(&mut self, device: &Device, resources: &StarTextureResources, courier: &mut Courier, all: bool) -> RendererResult<bool> {
        courier.sign_off(device, resources)?;
        while let Some(piece) = self.pieces.front() {
            if !all && courier.sent.len() >= UNDER_WAY {
                return Ok(false);
            }
            if let (Some(texture), Some(bytes)) = (&self.textures[piece.texture], &self.files[piece.texture]) {
                courier.sent.push(unsafe { send_piece(device, resources, texture.image, piece, &bytes[piece.bytes.clone()])? });
            }
            self.pieces.pop_front();
            if !all {
                break;
            }
        }
        Ok(self.pieces.is_empty())
    }
}

impl Courier {
    /// Lets go of the pieces that have arrived.
    fn sign_off(&mut self, device: &Device, resources: &StarTextureResources) -> RendererResult<()> {
        let mut index = 0;
        while index < self.sent.len() {
            if unsafe { device.get_fence_status(self.sent[index].fence)? } {
                unsafe { self.sent.swap_remove(index).destroy(device, resources) };
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    /// Nothing may be under way any more.
    pub(super) unsafe fn destroy(&mut self, device: &Device, resources: &StarTextureResources) {
        for sent in self.sent.drain(..) {
            sent.destroy(device, resources);
        }
    }
}

impl Sent {
    unsafe fn destroy(self, device: &Device, resources: &StarTextureResources) {
        device.destroy_fence(self.fence, None);
        device.free_command_buffers(resources.command_pool, &[self.commands]);
        self.staging.destroy(device);
    }
}

unsafe fn send_piece(device: &Device, resources: &StarTextureResources, image: vk::Image, piece: &Piece, bytes: &[u8]) -> RendererResult<Sent> {
    let staging = StagingBuffer::create(device, resources.memory_properties, bytes)?;
    let commands = match device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
        .command_pool(resources.command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))
    {
        Ok(commands) => commands[0],
        Err(error) => {
            staging.destroy(device);
            return Err(error.into());
        }
    };
    let fence = match device.create_fence(&vk::FenceCreateInfo::default(), None) {
        Ok(fence) => fence,
        Err(error) => {
            device.free_command_buffers(resources.command_pool, &[commands]);
            staging.destroy(device);
            return Err(error.into());
        }
    };
    let sent = Sent { staging, commands, fence };
    let submitted = (|| -> Result<(), vk::Result> {
        device.begin_command_buffer(commands, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
        let whole = vk::ImageMemoryBarrier::default().image(image).subresource_range(vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR).level_count(piece.mip_levels).layer_count(1));
        if piece.first {
            device.cmd_pipeline_barrier(commands, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(), &[], &[], &[whole
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED).new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)]);
        }
        device.cmd_copy_buffer_to_image(commands, sent.staging.buffer, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &piece.regions);
        if piece.last {
            // It waits for the pieces sent before, too: they are earlier in the queue.
            device.cmd_pipeline_barrier(commands, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(), &[], &[], &[whole
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL).new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]);
        }
        device.end_command_buffer(commands)?;
        device.queue_submit(resources.queue, &[vk::SubmitInfo::default().command_buffers(&[commands])], fence)
    })();
    if let Err(error) = submitted {
        sent.destroy(device, resources);
        return Err(error.into());
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every byte of the payload goes once, in order, to the texels it is of.
    #[test]
    fn the_pieces_make_up_the_whole_texture() {
        for (width, height, block, limit) in [(16_384u32, 8_192u32, 8u64, PIECE_BYTES), (8_192, 4_096, 16, PIECE_BYTES), (4_096, 2_048, 8, 100_000), (6, 5, 16, 32)] {
            let (mut mips, mut offset, mut size) = (Vec::new(), 0, (width, height));
            loop {
                mips.push(StarPanoramaMip { byte_offset: offset, width: size.0, height: size.1 });
                offset += u64::from(size.0.div_ceil(4)) * u64::from(size.1.div_ceil(4)) * block;
                if size == (1, 1) {
                    break;
                }
                size = ((size.0 / 2).max(1), (size.1 / 2).max(1));
            }
            let pieces = cut(0, block, &mips, limit);
            let (mut next, mut texels) = (0, vec![0u32; mips.len()]);
            for (index, piece) in pieces.iter().enumerate() {
                assert_eq!((piece.first, piece.last), (index == 0, index + 1 == pieces.len()));
                assert_eq!(piece.bytes.start, next, "no byte left out");
                assert!((piece.bytes.end - piece.bytes.start) as u64 <= limit, "{} bytes in a piece", piece.bytes.len());
                next = piece.bytes.end;
                for region in &piece.regions {
                    let level = region.image_subresource.mip_level as usize;
                    let mip = &mips[level];
                    assert_eq!(region.image_offset.y as u32, texels[level], "no row left out");
                    let at = piece.bytes.start as u64 + region.buffer_offset;
                    assert_eq!(at, mip.byte_offset + u64::from(texels[level] / 4) * u64::from(mip.width.div_ceil(4)) * block);
                    assert_eq!(region.image_extent.width, mip.width);
                    texels[level] += region.image_extent.height;
                }
            }
            assert_eq!(next as u64, offset);
            assert!(mips.iter().zip(&texels).all(|(mip, rows)| mip.height == *rows));
        }
    }
}
