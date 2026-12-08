//! The download and disk write speeds over the last few minutes, and their
//! graph.

use std::cell::Cell;

use iced::widget::canvas::{self, Cache, Frame, Geometry, LineDash, Path, Stroke};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme, mouse};

use crate::library::human_size;
use crate::{clock, theme};

/// How many one-second samples the graph keeps: three minutes.
pub const SAMPLES: usize = 180;

/// The longest the timer may take between two samples (it can slip a little)
/// before the seconds between them count as missing.
const LONGEST_TICK: u64 = 2;

/// Both speeds at one moment, in bytes per second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sample {
    /// Data arriving from the content servers, as served (compressed).
    pub download: u64,
    /// Files being written, uncompressed.
    pub disk: u64,
}

/// The last [`SAMPLES`] seconds, oldest first. A fixed ring: pushing a
/// sample never allocates.
#[derive(Debug)]
pub struct History {
    samples: [Sample; SAMPLES],
    /// When each sample was taken, as Unix seconds.
    times: [u64; SAMPLES],
    /// Where the next sample goes.
    next: usize,
    len: usize,
    /// Samples pushed in all, so bars can group whole seconds the same way
    /// from one sample to the next.
    pushed: u64,
}

impl Default for History {
    fn default() -> Self {
        History {
            samples: [Sample::default(); SAMPLES],
            times: [0; SAMPLES],
            next: 0,
            len: 0,
            pushed: 0,
        }
    }
}

impl History {
    /// Adds a sample taken at `at`, in Unix seconds. Seconds with no sample
    /// since the last one, such as while the download was paused, go in as
    /// zeros first, so the history always spans the last [`SAMPLES`] seconds.
    pub fn push(&mut self, sample: Sample, at: u64) {
        if let Some(last) = self.last_time()
            && at > last + LONGEST_TICK
        {
            let missing = (at - last - 1).min(SAMPLES as u64);
            for second in at - missing..at {
                self.put(Sample::default(), second);
            }
        }
        self.put(sample, at);
    }

    fn put(&mut self, sample: Sample, at: u64) {
        self.samples[self.next] = sample;
        self.times[self.next] = at;
        self.next = (self.next + 1) % SAMPLES;
        self.len = (self.len + 1).min(SAMPLES);
        self.pushed += 1;
    }

    /// When the newest sample was taken.
    fn last_time(&self) -> Option<u64> {
        (self.len > 0).then(|| self.times[(self.next + SAMPLES - 1) % SAMPLES])
    }

    /// How many samples it holds: [`SAMPLES`] once it is full.
    pub fn len(&self) -> usize {
        self.len
    }

    /// The samples, oldest first, each with its number counted from the
    /// first sample ever pushed.
    pub fn iter(&self) -> impl Iterator<Item = (u64, Sample)> + '_ {
        let first = self.pushed - self.len as u64;
        (0..self.len).map(move |i| (first + i as u64, self.samples[self.slot(first + i as u64)]))
    }

    /// Where sample number `n` (counted from the first ever pushed) is kept.
    fn slot(&self, n: u64) -> usize {
        let first = self.pushed - self.len as u64;
        let start = (self.next + SAMPLES - self.len) % SAMPLES;
        (start + (n - first) as usize) % SAMPLES
    }

    /// The number of the newest sample, counted from the first ever pushed.
    pub fn newest(&self) -> Option<u64> {
        self.pushed.checked_sub(1)
    }

    /// The newest sample.
    pub fn current(&self) -> Option<Sample> {
        self.newest().map(|n| self.samples[self.slot(n)])
    }

    /// The bar `back` bars before the newest, grouping `per_bar` seconds. A
    /// bar holds the same seconds however many samples follow, so bars don't
    /// shift as the graph moves. `None` past the oldest sample.
    pub fn bar(&self, per_bar: usize, back: u64) -> Option<Bar> {
        let per_bar = per_bar.max(1) as u64;
        let index = (self.newest()? / per_bar).checked_sub(back)?;
        let first = self.pushed - self.len as u64;
        let from = (index * per_bar).max(first);
        let to = ((index + 1) * per_bar).min(self.pushed);
        if from >= to {
            return None;
        }
        let sum = (from..to)
            .map(|n| self.samples[self.slot(n)])
            .fold(Sample::default(), |sum, s| Sample {
                download: sum.download + s.download,
                disk: sum.disk + s.disk,
            });
        let seconds = to - from;
        Some(Bar {
            index,
            back,
            first: from - index * per_bar,
            seconds,
            average: Sample {
                download: sum.download / seconds,
                disk: sum.disk / seconds,
            },
            span: (self.times[self.slot(from)], self.times[self.slot(to - 1)]),
        })
    }

    /// Every bar of `per_bar` seconds, newest first: see [`History::bar`].
    pub fn bars(&self, per_bar: usize) -> impl Iterator<Item = Bar> + '_ {
        (0..).map_while(move |back| self.bar(per_bar, back))
    }

    /// The fastest of each speed still in the history.
    pub fn peak(&self) -> Sample {
        self.iter().fold(Sample::default(), |peak, (_, s)| Sample {
            download: peak.download.max(s.download),
            disk: peak.disk.max(s.disk),
        })
    }
}

/// A bar of the graph: a few seconds of samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    /// Which bar it is, counted from the first sample ever pushed; it keeps
    /// its number as samples arrive.
    pub index: u64,
    /// How many bars back from the newest it is.
    pub back: u64,
    /// Where its first second sits in its slot, and how many seconds it has:
    /// the oldest bar may have lost its first seconds, and the newest may not
    /// have all of its seconds yet.
    pub first: u64,
    pub seconds: u64,
    /// Both speeds, averaged over its seconds.
    pub average: Sample,
    /// When its oldest and newest samples were taken, as Unix seconds.
    pub span: (u64, u64),
}

/// When a bar's seconds were, for its hover card, using `time_of_day` to
/// print each: "14:32:07", or "14:32:05–14:32:07" for several seconds.
pub fn when((from, to): (u64, u64), time_of_day: impl Fn(u64) -> String) -> String {
    if from == to {
        time_of_day(to)
    } else {
        format!("{}–{}", time_of_day(from), time_of_day(to))
    }
}

/// A speed in bytes and bits per second: "12.3 MB/s · 98.4 Mbit/s".
pub fn verbose(bytes_per_sec: u64) -> String {
    let bits = human_size(bytes_per_sec.saturating_mul(8));
    let bits = bits.strip_suffix('B').map_or(bits.clone(), |unit| format!("{unit}bit"));
    format!("{}/s · {bits}/s", human_size(bytes_per_sec))
}

/// The speed at the top of the graph: a little above the peak, so the line
/// never touches the edge. The bandwidth limit raises it only when it is near
/// the peak; a limit far above it would flatten the lines to the floor.
pub fn scale_top(peak: u64, limit: u64) -> u64 {
    let shown = if limit > 0 && limit <= peak.saturating_mul(2) {
        peak.max(limit)
    } else {
        peak
    };
    (shown.saturating_add(shown / 8)).max(1)
}

/// The colour of the download speed's bars, in the graph and its legend.
pub const DOWNLOAD_COLOR: Color = theme::ACCENT;
/// The colour of the disk write speed's line, in the graph and its legend.
pub const DISK_COLOR: Color = theme::TEXT;

/// The width a bar of the download speed aims for, gap included.
const BAR_PITCH: f32 = 6.0;
const BAR_GAP: f32 = 2.0;

/// The graph of a [`History`]: the download speed as bars, the disk write
/// speed as a line over them, and a dashed line at the bandwidth limit. The
/// background is left clear, so it can sit over a picture. It draws into
/// `cache`, so it is only drawn again when the cache is cleared (a new
/// sample, a new limit) or the graph changes size. Hovering a bar lights it
/// and shows both speeds for its seconds in a card.
pub struct Graph<'a> {
    /// The speeds to draw.
    pub history: &'a History,
    /// The bandwidth limit in bytes per second; 0 for no limit.
    pub limit: u64,
    /// The graph as last drawn, kept by the app between frames; the app
    /// clears it when a sample arrives or the limit changes.
    pub cache: &'a Cache,
}

/// What the graph keeps between frames for hovering. The hover layer (the
/// lit bar and its card) is drawn into its own cache, and drawn again only
/// when the pointer moves onto another bar or that bar changes, so moving
/// the pointer within a bar costs nothing.
#[derive(Default)]
pub struct Hover {
    /// The slot under the pointer, in bars back from the right edge; `None`
    /// when the pointer is elsewhere.
    slot: Option<u64>,
    /// The hover layer as last drawn, and what it was drawn for.
    layer: Cache,
    drawn: Cell<Option<HoverKey>>,
}

/// Everything the hover layer depends on, besides the graph's size (which
/// its cache watches itself).
#[derive(Clone, Copy, PartialEq)]
struct HoverKey {
    bar: Bar,
    per_bar: usize,
    top: u64,
}

/// How the graph's width splits into seconds and bars.
struct Layout {
    width: f32,
    /// The width of one second.
    second: f32,
    per_bar: usize,
    /// The width of one bar's slot, gap included.
    pitch: f32,
}

impl Layout {
    fn new(width: f32) -> Layout {
        // Three minutes span the width, the newest bar at the right edge.
        let second = width / SAMPLES as f32;
        let per_bar = (BAR_PITCH / second).ceil().max(1.0) as usize;
        Layout {
            width,
            second,
            per_bar,
            pitch: per_bar as f32 * second,
        }
    }

    /// The left edge of the slot `back` bars from the right.
    fn slot_left(&self, back: u64) -> f32 {
        self.width - (back + 1) as f32 * self.pitch
    }

    /// The slot under `x`, in bars back from the right edge.
    fn slot_at(&self, x: f32) -> u64 {
        ((self.width - x) / self.pitch).max(0.0) as u64
    }

    /// Where sample number `n` sits across the graph, given the number of
    /// the newest: in the middle of its second, inside its bar's slot.
    fn x(&self, n: u64, newest: u64) -> f32 {
        let per_bar = self.per_bar as u64;
        let back = newest / per_bar - n / per_bar;
        self.slot_left(back) + ((n % per_bar) as f32 + 0.5) * self.second
    }
}

impl<Message> canvas::Program<Message> for Graph<'_> {
    type State = Hover;

    fn update(
        &self,
        hover: &mut Hover,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if !matches!(event, canvas::Event::Mouse(_)) {
            return None;
        }
        let layout = Layout::new(bounds.width);
        let slot = cursor.position_in(bounds).map(|at| layout.slot_at(at.x));
        (slot != hover.slot).then(|| {
            hover.slot = slot;
            canvas::Action::request_redraw()
        })
    }

    fn draw(
        &self,
        hover: &Hover,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let graph = self.cache.draw(renderer, bounds.size(), |frame| self.paint(frame));
        let layout = Layout::new(bounds.width);
        let Some(bar) = hover.slot.and_then(|back| self.history.bar(layout.per_bar, back)) else {
            return vec![graph];
        };
        let key = HoverKey {
            bar,
            per_bar: layout.per_bar,
            top: self.top(),
        };
        if hover.drawn.get() != Some(key) {
            hover.layer.clear();
            hover.drawn.set(Some(key));
        }
        let layer = hover
            .layer
            .draw(renderer, bounds.size(), |frame| paint_hover(frame, &layout, key));
        vec![graph, layer]
    }
}

impl Graph<'_> {
    /// The speed at the top of the graph, in bytes per second.
    fn top(&self) -> u64 {
        let peak = self.history.peak();
        scale_top(peak.download.max(peak.disk), self.limit)
    }

    fn paint(&self, frame: &mut Frame) {
        let (width, height) = (frame.width(), frame.height());
        let top = self.top() as f32;
        let y = |rate: u64| height - rate as f32 / top * height;
        let layout = Layout::new(width);

        for bar in self.history.bars(layout.per_bar) {
            fill_bar(frame, &layout, bar, top, DOWNLOAD_COLOR);
        }

        if self.limit > 0 && (self.limit as f32) < top {
            let at = y(self.limit);
            frame.stroke(
                &Path::line(Point::new(0.0, at), Point::new(width, at)),
                Stroke {
                    line_dash: LineDash {
                        segments: &[4.0, 4.0],
                        offset: 0,
                    },
                    ..Stroke::default().with_color(theme::FAINT).with_width(1.0)
                },
            );
        }

        let Some(newest) = self.history.newest() else { return };
        if self.history.len() < 2 {
            return;
        }
        let disk = Path::new(|path| {
            for (i, (n, sample)) in self.history.iter().enumerate() {
                let point = Point::new(layout.x(n, newest), y(sample.disk));
                if i == 0 {
                    path.move_to(point);
                } else {
                    path.line_to(point);
                }
            }
        });
        frame.stroke(
            &disk,
            Stroke::default()
                .with_color(DISK_COLOR)
                .with_width(1.5)
                .with_line_join(canvas::LineJoin::Round),
        );
    }
}

/// The hover card's size and type.
const CARD_WIDTH: f32 = 250.0;
const CARD_PADDING: f32 = 8.0;
const CARD_TEXT: f32 = 12.0;
const LINE: f32 = 16.0;

/// The hovered bar, lit, and a card beside it with its seconds' speeds and
/// when they were, kept inside the graph.
fn paint_hover(frame: &mut Frame, layout: &Layout, key: HoverKey) {
    let HoverKey { bar, top, .. } = key;
    fill_bar(frame, layout, bar, top as f32, theme::ACCENT_HOVER);

    let size = Size::new(CARD_WIDTH, CARD_PADDING * 2.0 + LINE * 3.0);
    let left = layout.slot_left(bar.back);
    let right = left + layout.pitch;
    // Beside the bar, on whichever side has room.
    let x = if right + 8.0 + size.width <= layout.width {
        right + 8.0
    } else {
        (left - 8.0 - size.width).max(0.0)
    };
    let corner = Point::new(x, (frame.height() - size.height).max(0.0) / 2.0);
    let card = Path::rounded_rectangle(corner, size, theme::RADIUS.into());
    frame.fill(&card, theme::SURFACE_LOW);
    frame.stroke(&card, Stroke::default().with_color(theme::BORDER).with_width(1.0));

    let mut line = |content: String, row: usize, right: bool, color: Color, font: iced::Font| {
        let (x, align) = if right {
            (corner.x + size.width - CARD_PADDING, iced::alignment::Horizontal::Right)
        } else {
            (corner.x + CARD_PADDING, iced::alignment::Horizontal::Left)
        };
        frame.fill_text(canvas::Text {
            content,
            position: Point::new(x, corner.y + CARD_PADDING + row as f32 * LINE),
            color,
            size: CARD_TEXT.into(),
            font,
            align_x: align.into(),
            ..canvas::Text::default()
        });
    };
    line(
        when(bar.span, clock::local_time_of_day),
        0,
        false,
        theme::MUTED,
        theme::MEDIUM,
    );
    for (row, (label, value)) in [
        ("Download", verbose(bar.average.download)),
        ("Disk write", format!("{}/s", human_size(bar.average.disk))),
    ]
    .into_iter()
    .enumerate()
    {
        line(label.to_owned(), row + 1, false, theme::MUTED, theme::BODY);
        line(value, row + 1, true, theme::TEXT, theme::MEDIUM);
    }
}

/// Draws a bar of the download speed in its slot, as wide as the seconds it
/// has and as tall as its average download against `top`.
fn fill_bar(frame: &mut Frame, layout: &Layout, bar: Bar, top: f32, color: Color) {
    let height = frame.height();
    let bar_height = bar.average.download as f32 / top * height;
    if bar_height <= 0.0 {
        return;
    }
    let left = layout.slot_left(bar.back) + bar.first as f32 * layout.second + BAR_GAP / 2.0;
    let width = (bar.seconds as f32 * layout.second - BAR_GAP).max(1.0);
    frame.fill_rectangle(
        Point::new(left, height - bar_height),
        Size::new(width, bar_height),
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(download: u64, disk: u64) -> Sample {
        Sample { download, disk }
    }

    /// A history of `samples` taken one second apart, from second 1000.
    fn history(samples: impl IntoIterator<Item = Sample>) -> History {
        let mut history = History::default();
        for (i, s) in samples.into_iter().enumerate() {
            history.push(s, 1_000 + i as u64);
        }
        history
    }

    fn downloads(history: &History) -> Vec<u64> {
        history.iter().map(|(_, s)| s.download).collect()
    }

    #[test]
    fn starts_empty() {
        let history = History::default();
        assert_eq!(history.len(), 0);
        assert_eq!(history.current(), None);
        assert_eq!(history.newest(), None);
        assert_eq!(history.peak(), Sample::default());
        assert_eq!(history.bars(3).count(), 0);
    }

    #[test]
    fn keeps_samples_oldest_first() {
        let history = history([sample(10, 40), sample(30, 20), sample(20, 60)]);
        assert_eq!(
            history.iter().collect::<Vec<_>>(),
            [(0, sample(10, 40)), (1, sample(30, 20)), (2, sample(20, 60))]
        );
        assert_eq!(history.current(), Some(sample(20, 60)));
    }

    #[test]
    fn peaks_each_speed_on_its_own() {
        let history = history([sample(10, 40), sample(30, 20), sample(20, 60)]);
        assert_eq!(history.peak(), sample(30, 60));
    }

    #[test]
    fn drops_the_oldest_when_full() {
        let history = history((0..SAMPLES as u64 + 5).map(|rate| sample(rate, 0)));
        assert_eq!(history.len(), SAMPLES);
        assert_eq!(history.iter().next(), Some((5, sample(5, 0))));
        assert_eq!(history.current(), Some(sample(SAMPLES as u64 + 4, 0)));
        let rates = downloads(&history);
        assert!(rates.windows(2).all(|w| w[1] == w[0] + 1));
    }

    #[test]
    fn peak_forgets_what_fell_out() {
        let history = history(std::iter::once(sample(1_000, 2_000)).chain((0..SAMPLES).map(|_| sample(5, 7))));
        assert_eq!(history.peak(), sample(5, 7));
    }

    #[test]
    fn a_slow_tick_is_not_a_gap() {
        let mut history = History::default();
        history.push(sample(5, 5), 100);
        // The timer slipped: two seconds on the clock, one tick.
        history.push(sample(6, 6), 102);
        assert_eq!(downloads(&history), [5, 6]);
    }

    #[test]
    fn missing_seconds_go_in_as_zeros() {
        let mut history = History::default();
        history.push(sample(5, 5), 100);
        // Paused for a while, then resumed.
        history.push(sample(6, 6), 105);
        assert_eq!(downloads(&history), [5, 0, 0, 0, 0, 6]);
        let times: Vec<_> = history.bars(1).map(|b| b.span.0).collect();
        assert_eq!(times, [105, 104, 103, 102, 101, 100]);
    }

    #[test]
    fn a_long_gap_leaves_only_zeros_before_the_sample() {
        let mut history = history((0..10).map(|_| sample(9, 9)));
        history.push(sample(6, 6), 1_000 + 10 + 3_600);
        assert_eq!(history.len(), SAMPLES);
        let rates = downloads(&history);
        assert!(rates[..SAMPLES - 1].iter().all(|&r| r == 0));
        assert_eq!(rates[SAMPLES - 1], 6);
    }

    #[test]
    fn bars_average_whole_groups_newest_first() {
        let history = history([1, 2, 3, 4, 5, 6, 7].map(|rate| sample(rate, 0)));
        // Seconds 0-2, 3-5, and 6 so far.
        let bars: Vec<_> = history
            .bars(3)
            .map(|b| (b.back, b.average.download, b.first, b.seconds, b.span))
            .collect();
        assert_eq!(
            bars,
            [
                (0, 7, 0, 1, (1_006, 1_006)),
                (1, 5, 0, 3, (1_003, 1_005)),
                (2, 2, 0, 3, (1_000, 1_002))
            ]
        );
    }

    #[test]
    fn bars_keep_their_seconds_as_samples_arrive() {
        let history = history((0..SAMPLES as u64 + 1).map(|rate| sample(rate, 0)));
        // Second 0 fell out: the oldest bar holds seconds 1 and 2 only, in
        // the last two places of its slot, not a new grouping of 1, 2 and 3.
        let oldest = history.bars(3).last().unwrap();
        assert_eq!(
            (oldest.back, oldest.first, oldest.seconds, oldest.average.download),
            (60, 1, 2, 1)
        );
        let newest = history.bar(3, 0).unwrap();
        assert_eq!(
            (newest.index, newest.seconds, newest.average.download),
            (60, 1, SAMPLES as u64)
        );
    }

    #[test]
    fn bars_average_the_disk_speed_too() {
        let history = history([sample(1, 10), sample(3, 30)]);
        let bar = history.bar(2, 0).unwrap();
        assert_eq!(bar.average, sample(2, 20));
        assert_eq!(bar.span, (1_000, 1_001));
    }

    #[test]
    fn no_bar_past_the_oldest() {
        let history = history([sample(1, 1); 4]);
        assert_eq!(history.bars(2).count(), 2);
        assert_eq!(history.bar(2, 2), None);
    }

    #[test]
    fn samples_sit_in_their_bars_slot() {
        // 180 px: one pixel a second, six seconds a bar.
        let layout = Layout::new(180.0);
        assert_eq!(layout.per_bar, 6);
        // Newest sample 13 is the second second of bar 2, the newest bar.
        assert_eq!(layout.slot_left(0), 174.0);
        assert_eq!(layout.x(13, 13), 175.5);
        // Sample 11 ends bar 1, the slot before it.
        assert_eq!(layout.x(11, 13), 173.5);
        assert_eq!(layout.slot_at(175.0), 0);
        assert_eq!(layout.slot_at(173.9), 1);
    }

    #[test]
    fn hover_card_says_when() {
        let clock = |s: u64| format!("t{s}");
        assert_eq!(when((7, 7), clock), "t7");
        assert_eq!(when((5, 7), clock), "t5–t7");
    }

    #[test]
    fn hover_card_gives_bytes_and_bits() {
        assert_eq!(verbose(12_300_000), "12.3 MB/s · 98.4 Mbit/s");
        assert_eq!(verbose(500), "500 B/s · 4.0 Kbit/s");
    }

    #[test]
    fn scale_sits_above_the_peak() {
        assert_eq!(scale_top(800, 0), 900);
        assert_eq!(scale_top(0, 0), 1);
    }

    #[test]
    fn scale_includes_a_nearby_limit() {
        assert_eq!(scale_top(800, 1_000), 1_125);
        // A limit below the peak (just set, say) doesn't lower the scale.
        assert_eq!(scale_top(800, 400), 900);
    }

    #[test]
    fn scale_ignores_a_faraway_limit() {
        assert_eq!(scale_top(800, 100_000), 900);
    }
}
