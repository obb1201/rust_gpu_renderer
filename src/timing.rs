//! Measuring how long the GPU takes to draw a frame, and summarising many measurements.
//!
//! The window's frame rate can't tell us how fast we draw, because vsync holds it near
//! the monitor's refresh rate. Instead we ask the GPU itself to write down the time.
//!
//! A **timestamp query** is a command we record into a pass. When the GPU reaches that
//! point, it writes its own clock (a count of "ticks") into a slot of a `QuerySet`. We
//! put one timestamp at the start of a pass and one at its end. The difference, times
//! the length of one tick, is how long the GPU spent on that pass.
//!
//! The GPU writes these numbers long after the CPU recorded the commands, so we can't
//! read them straight away. We copy them into a buffer the CPU can read, ask wgpu to map
//! that buffer, and pick up the numbers in a later frame, once the GPU is done.

use std::sync::mpsc;

/// Each pass gets two timestamps: one when it begins and one when it ends.
const QUERIES_PER_PASS: u32 = 2;

/// The middle, the 95th percentile and the largest of a list of numbers.
#[derive(Debug, PartialEq)]
pub struct Stats {
    pub median: f64,
    pub p95: f64,
    pub max: f64,
}

/// Works out the median, p95 and max of `samples`. Returns `None` for an empty list.
///
/// - median: the middle value after sorting. With an even count it is the mean of the
///   two middle values.
/// - p95 ("nearest rank"): sort, then take the value at index `ceil(0.95 * n) - 1`.
///   At least 95% of the samples are less than or equal to it.
pub fn summarize(samples: &[f64]) -> Option<Stats> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    // `f64` has no total order because of NaN, so `sort()` doesn't exist for it.
    // `total_cmp` gives one (NaN sorts last), which is all we need here.
    sorted.sort_by(f64::total_cmp);

    let n = sorted.len();
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    };
    let p95_index = (0.95 * n as f64).ceil() as usize - 1;

    Some(Stats {
        median,
        p95: sorted[p95_index],
        max: sorted[n - 1],
    })
}

/// The GPU times of one frame, in milliseconds.
#[derive(Debug)]
pub struct GpuFrameTimes {
    /// From the start of the first pass to the end of the last pass, by time.
    /// This is not the sum of the passes: it also counts any gap between them.
    pub frame: f64,
    /// Each pass's name and how long it took.
    pub passes: Vec<(&'static str, f64)>,
}

/// Where the readback buffer is. It is either free for the next frame to copy
/// timestamps into, or waiting for wgpu to map it so the CPU can read it.
///
/// One enum instead of two booleans: there is no way to be "free" and "waiting" at once.
enum Readback {
    Free,
    /// The receiver gets the result of `map_async` once the GPU is done.
    Waiting(mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>),
}

/// Writes timestamps around each render pass and reads them back without ever
/// making the CPU wait for the GPU.
pub struct GpuTimer {
    query_set: wgpu::QuerySet,
    // The GPU first "resolves" the query set (turns it into plain u64 numbers) into this
    // buffer. Resolve can only write to a QUERY_RESOLVE buffer, and the CPU can't read those,
    // so we then copy the numbers into `readback_buffer`, which the CPU can map.
    resolve_buffer: wgpu::Buffer,
    readback_buffer: wgpu::Buffer,
    readback: Readback,
    // How many nanoseconds one tick of the GPU clock lasts. It differs between GPUs.
    period_ns: f64,
    pass_names: &'static [&'static str],
}

impl GpuTimer {
    /// Makes a timer for passes with the given names. Pass `i` in a frame uses
    /// `pass_writes(i)`. The device must have `Features::TIMESTAMP_QUERY`.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass_names: &'static [&'static str],
    ) -> GpuTimer {
        let count = pass_names.len() as u32 * QUERIES_PER_PASS;
        let query_set = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("timestamp queries"),
            ty: wgpu::QueryType::Timestamp,
            count,
        });
        // Each resolved timestamp is a u64: QUERY_SIZE (8) bytes.
        let size = count as u64 * wgpu::QUERY_SIZE as u64;
        let resolve_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timestamp resolve buffer"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timestamp readback buffer"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        GpuTimer {
            query_set,
            resolve_buffer,
            readback_buffer,
            readback: Readback::Free,
            period_ns: queue.get_timestamp_period() as f64,
            pass_names,
        }
    }

    /// The timestamps for pass number `pass` of this frame, to put in the pass's
    /// `RenderPassDescriptor::timestamp_writes`.
    ///
    /// Returns `None` while the readback buffer is waiting to be read. That frame is
    /// then not timed, so the result we are waiting for is never overwritten.
    pub fn pass_writes(&self, pass: usize) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let Readback::Free = self.readback else {
            return None;
        };
        let begin = pass as u32 * QUERIES_PER_PASS;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(begin + 1),
        })
    }

    /// `pass_writes` for a compute pass.
    pub fn compute_pass_writes(&self, pass: usize) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        self.pass_writes(pass)
            .map(|w| wgpu::ComputePassTimestampWrites {
                query_set: w.query_set,
                beginning_of_pass_write_index: w.beginning_of_pass_write_index,
                end_of_pass_write_index: w.end_of_pass_write_index,
            })
    }

    /// Records, at the end of a frame, the commands that copy this frame's timestamps
    /// into the readback buffer. Does nothing on a frame that was not timed.
    pub fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        let Readback::Free = self.readback else {
            return;
        };
        let count = self.pass_names.len() as u32 * QUERIES_PER_PASS;
        encoder.resolve_query_set(&self.query_set, 0..count, &self.resolve_buffer, 0);
        encoder.copy_buffer_to_buffer(
            &self.resolve_buffer,
            0,
            &self.readback_buffer,
            0,
            self.resolve_buffer.size(),
        );
    }

    /// Call right after submitting the frame. If this frame was timed, asks wgpu to map
    /// the readback buffer once the GPU has finished it.
    ///
    /// `map_async` only starts the request. wgpu calls our closure during a later
    /// `device.poll`, and the closure sends the result through a channel.
    pub fn after_submit(&mut self) {
        let Readback::Free = self.readback else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.readback_buffer
            .map_async(wgpu::MapMode::Read, .., move |result| {
                // If the receiver is gone there is no one to tell, so ignore the error.
                let _ = sender.send(result);
            });
        self.readback = Readback::Waiting(receiver);
    }

    /// Checks, without blocking, whether the last timed frame's results have arrived.
    /// If they have, returns them and frees the buffer for the next frame.
    pub fn read(&mut self, device: &wgpu::Device) -> Option<GpuFrameTimes> {
        let Readback::Waiting(receiver) = &self.readback else {
            return None;
        };
        // `Poll` checks once and returns at once. This is when wgpu runs the
        // map callback, if the GPU has finished.
        if let Err(e) = device.poll(wgpu::PollType::Poll) {
            log::warn!("polling the GPU failed: {e}");
            return None;
        }
        match receiver.try_recv() {
            // Not mapped yet. Try again next frame.
            Err(mpsc::TryRecvError::Empty) => return None,
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                log::warn!("failed to map the timestamp buffer: {e}");
                self.readback = Readback::Free;
                return None;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                log::warn!("the timestamp map callback was dropped");
                self.readback = Readback::Free;
                return None;
            }
        }

        // Copy the ticks out of the mapped memory. `pod_collect_to_vec` turns the bytes into
        // u64s without needing the memory to be 8-byte aligned. `map` ends the borrow of the
        // buffer's memory before we unmap it.
        let ticks: Result<Vec<u64>, _> = self
            .readback_buffer
            .get_mapped_range(..)
            .map(|mapped| bytemuck::pod_collect_to_vec(&mapped[..]));
        self.readback_buffer.unmap();
        self.readback = Readback::Free;
        let ticks = match ticks {
            Ok(ticks) => ticks,
            Err(e) => {
                log::warn!("failed to read the timestamp buffer: {e}");
                return None;
            }
        };

        let to_ms = |begin: u64, end: u64| {
            // `saturating_sub` gives 0 instead of a panic if a GPU ever reports an end
            // before the begin.
            end.saturating_sub(begin) as f64 * self.period_ns / 1e6
        };
        let passes = self
            .pass_names
            .iter()
            // `as_chunks` views the list as pairs: [begin, end] for each pass, in order.
            .zip(ticks.as_chunks::<{ QUERIES_PER_PASS as usize }>().0)
            .map(|(name, [begin, end])| (*name, to_ms(*begin, *end)))
            .collect();
        let (begin, end) = frame_span(&ticks);
        Some(GpuFrameTimes {
            frame: to_ms(begin, end),
            passes,
        })
    }
}

/// The first begin and the last end of a frame's `[begin, end]` timestamp pairs, by
/// time rather than by their place in the list, so a pass list out of frame order
/// still gives the whole frame.
fn frame_span(ticks: &[u64]) -> (u64, u64) {
    let pairs = ticks.as_chunks::<{ QUERIES_PER_PASS as usize }>().0;
    let begin = pairs.iter().map(|[begin, _]| *begin).min().unwrap_or(0);
    let end = pairs.iter().map(|[_, end]| *end).max().unwrap_or(0);
    (begin, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_spans_from_the_first_begin_to_the_last_end() {
        // Passes listed out of frame order (the second ran first) and an empty pass
        // whose begin and end are equal.
        let ticks = [300, 400, 100, 250, 260, 260];
        assert_eq!(frame_span(&ticks), (100, 400));
    }

    #[test]
    fn empty_input_has_no_stats() {
        assert_eq!(summarize(&[]), None);
    }

    #[test]
    fn one_sample_is_every_stat() {
        assert_eq!(
            summarize(&[4.5]),
            Some(Stats {
                median: 4.5,
                p95: 4.5,
                max: 4.5
            })
        );
    }

    #[test]
    fn one_to_twenty() {
        // Even count: median is the mean of the 10th and 11th values, (10 + 11) / 2.
        // p95: ceil(0.95 * 20) - 1 = 18, and the value at index 18 is 19.
        let samples: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(
            summarize(&samples),
            Some(Stats {
                median: 10.5,
                p95: 19.0,
                max: 20.0
            })
        );
    }

    #[test]
    fn order_of_input_does_not_matter() {
        // Odd count: median is the middle value, 3.
        // p95: ceil(0.95 * 5) - 1 = 4, the last value, 9.
        assert_eq!(
            summarize(&[9.0, 1.0, 3.0, 7.0, 2.0]),
            Some(Stats {
                median: 3.0,
                p95: 9.0,
                max: 9.0
            })
        );
    }
}
