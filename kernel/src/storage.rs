//! One private frame for the dedicated read-only function. No caller
//! receives the frame back until all device and CPU access has ended.
mod pci;

use crate::memory::Frames;
use core::hint::spin_loop;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::reject::Reject;
use kest_kernel_core::virtio::{self, Submitted};

pub(crate) enum Stage {
    Ready,
    Submitted,
    Used,
}

pub(crate) struct Disk {
    layout: virtio::Disk,
    frame: Option<Frame>,
}

impl Disk {
    pub(crate) fn open(frames: &mut Frames<'_>, layout: virtio::Disk) -> Result<Self, Reject> {
        // Validate even an empty grant before allowing either program to run.
        let device = pci::Device::open(layout)?;
        if !device.reset().verified() {
            return Err(Reject::BlockActive);
        }
        let frame = frames.allocate().map_err(|_| Reject::BlockSetup)?;
        Ok(Self {
            layout,
            frame: Some(frame),
        })
    }

    pub(crate) fn address(&self) -> u64 {
        self.frame.as_ref().unwrap().address()
    }

    pub(crate) fn read(
        &mut self,
        frames: &mut Frames<'_>,
        offset: u64,
        count: u8,
        mut checkpoint: impl FnMut(Stage, &Submitted, &mut Frames<'_>) -> Result<(), Reject>,
    ) -> Result<[u8; 64], Reject> {
        let plan = self.layout.read(offset, count)?;
        let device = pci::Device::open(self.layout)?;
        let mut frame = self.frame.take().unwrap();
        let base = frame.address();
        // Initialise the entire frame, including the used ring and data.
        frames.write(&mut frame, plan.initial(base));
        let queue = Submitted::new(frame);
        let result = (|| {
            if !frames.matches(queue.frame(), plan.initial(base)) {
                return Err(Reject::BlockSetup);
            }
            device.configure(&queue)?;
            checkpoint(Stage::Ready, &queue, frames)?;
            device.submit()?;
            checkpoint(Stage::Submitted, &queue, frames)?;
            let seen = frames.inspect(queue.frame(), |read| {
                for _ in 0..1_000_000 {
                    if virtio::used_index(read(virtio::USED / 8)) != 0 {
                        return true;
                    }
                    spin_loop();
                }
                false
            });
            if !seen || !device.running() {
                return Err(Reject::BlockCompletion);
            }
            checkpoint(Stage::Used, &queue, frames)
        })();
        // Losing the token prevents release even if the read succeeded.
        let frame = queue.retire(device.reset())?;
        let result = result.and_then(|()| frames.inspect(&frame, |read| plan.completion(read)));
        frames.assert_program_inactive();
        self.frame = Some(frame);
        result
    }

    pub(crate) fn release(self, frames: &mut Frames<'_>) {
        let Some(frame) = self.frame else {
            crate::reject::report(Reject::BlockActive)
        };
        frames.assert_program_inactive();
        frames.release(frame);
    }
}
