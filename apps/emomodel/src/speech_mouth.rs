const NS_PER_MS: u64 = 1_000_000;
const MAX_TRANSITION_MS: f64 = 35.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MouthShape {
    /// Blend weights in A, E, I, O, U order. The remaining weight is closed.
    pub(crate) weights: [f32; 5],
}

impl MouthShape {
    pub(crate) const CLOSED: Self = Self { weights: [0.0; 5] };

    fn vowel(index: usize, weight: f32) -> Self {
        let mut shape = Self::CLOSED;
        shape.weights[index] = weight;
        shape
    }

    fn blend(self, next: Self, progress: f64) -> Self {
        let t = progress as f32;
        let eased = t * t * (3.0 - 2.0 * t);
        Self {
            weights: std::array::from_fn(|i| {
                self.weights[i] + (next.weights[i] - self.weights[i]) * eased
            }),
        }
    }
}

struct Span {
    end_ms: u64,
    shape: MouthShape,
}

/// Approximate vowel timing from the text PTTS is playing.
pub(crate) struct SpeechMouth {
    spans: Vec<Span>,
}

impl SpeechMouth {
    pub(crate) fn new(text: &str) -> Self {
        let mut plan = Self { spans: Vec::new() };
        let mut word = Vec::new();
        plan.push(MouthShape::CLOSED, 25);
        for ch in text.chars() {
            if ch.is_alphanumeric() {
                word.push(ch);
            } else if ch != '\'' && ch != '’' {
                plan.push_word(&word);
                word.clear();
                if let Some(pause) = pause_ms(ch) {
                    // Treat repeated whitespace and punctuation as one pause.
                    let previous_end = plan.spans.iter().nth_back(1).map_or(0, |span| span.end_ms);
                    let last = plan.spans.last_mut().unwrap();
                    if last.shape == MouthShape::CLOSED {
                        last.end_ms = last.end_ms.max(previous_end + pause);
                    } else {
                        plan.push(MouthShape::CLOSED, pause);
                    }
                }
            }
        }
        plan.push_word(&word);
        plan.push(MouthShape::CLOSED, 75);
        plan
    }

    pub(crate) fn estimated_duration_ns(&self) -> u64 {
        self.spans.last().unwrap().end_ms.saturating_mul(NS_PER_MS)
    }

    /// A zero playback duration selects the estimate until PTTS provides one.
    pub(crate) fn sample(&self, elapsed_ns: u64, duration_ns: u64) -> MouthShape {
        let duration_ns = if duration_ns == 0 {
            self.estimated_duration_ns()
        } else {
            duration_ns
        };
        if elapsed_ns >= duration_ns {
            return MouthShape::CLOSED;
        }

        let total_ms = self.spans.last().unwrap().end_ms as f64;
        let now_ms = (elapsed_ns as f64 / duration_ns as f64) * total_ms;
        let index = self
            .spans
            .partition_point(|span| span.end_ms as f64 <= now_ms);
        let Some(current) = self.spans.get(index) else {
            return MouthShape::CLOSED;
        };
        let start = self.end_before(index);
        let end = current.end_ms as f64;
        let width = end - start;

        // Keep fades in text time so an update to the playback duration can
        // preserve the current shape by preserving normalized progress.
        if let Some(previous) = index.checked_sub(1).map(|i| &self.spans[i]) {
            let radius = MAX_TRANSITION_MS.min(width.min(start - self.end_before(index - 1)) * 0.3);
            if now_ms - start < radius {
                return previous
                    .shape
                    .blend(current.shape, 0.5 + (now_ms - start) / (2.0 * radius));
            }
        }
        if let Some(next) = self.spans.get(index + 1) {
            let radius = MAX_TRANSITION_MS.min(width.min(next.end_ms as f64 - end) * 0.3);
            if end - now_ms < radius {
                return current
                    .shape
                    .blend(next.shape, 0.5 - (end - now_ms) / (2.0 * radius));
            }
        }
        current.shape
    }

    fn end_before(&self, index: usize) -> f64 {
        index
            .checked_sub(1)
            .map_or(0.0, |i| self.spans[i].end_ms as f64)
    }

    fn push(&mut self, shape: MouthShape, duration_ms: u64) {
        let end_ms = self.spans.last().map_or(0, |span| span.end_ms) + duration_ms;
        self.spans.push(Span { end_ms, shape });
    }

    fn push_word(&mut self, word: &[char]) {
        let mut vowels = word
            .iter()
            .enumerate()
            .filter_map(|(i, &ch)| vowel(ch).map(|vowel| (i, vowel)));
        let mut upcoming = vowels.next();
        let has_vowel = upcoming.is_some();
        let mut last = None;
        for (i, &ch) in word.iter().enumerate() {
            let (shape, duration) = if let Some((at, index)) = upcoming
                && at == i
            {
                last = Some(index);
                upcoming = vowels.next();
                (MouthShape::vowel(index, 1.0), 86)
            } else if !has_vowel {
                // Initialisms, numbers, and scripts without Latin vowel
                // letters still get occasional syllable-like mouth movement.
                let index = [1, 0, 4][(i / 2) % 3];
                let weight = if i % 2 == 0 { 0.65 } else { 0.24 };
                (MouthShape::vowel(index, weight), 74)
            } else if matches!(ch, 'm' | 'b' | 'p' | 'M' | 'B' | 'P') {
                (MouthShape::CLOSED, 44)
            } else {
                let index = last.or(upcoming.map(|(_, index)| index)).unwrap();
                (MouthShape::vowel(index, 0.36), 52)
            };
            self.push(shape, duration);
        }
    }
}

fn vowel(ch: char) -> Option<usize> {
    match ch.to_lowercase().next()? {
        'a' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'æ' | 'ā' | 'ă' | 'ą' => Some(0),
        'e' | 'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => Some(1),
        'i' | 'ì' | 'í' | 'î' | 'ï' | 'ī' | 'ı' => Some(2),
        'o' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'œ' | 'ő' => Some(3),
        'u' | 'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => Some(4),
        _ => None,
    }
}

fn pause_ms(ch: char) -> Option<u64> {
    match ch {
        '.' | '!' | '?' | '…' | '。' | '！' | '？' | '\r' | '\n' => Some(185),
        ',' | ';' | ':' | '–' | '—' | '，' | '、' | '；' | '：' => Some(110),
        ch if ch.is_whitespace() => Some(28),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ms(plan: &SpeechMouth, ms: u64) -> MouthShape {
        plan.sample(ms * NS_PER_MS, 0)
    }

    #[test]
    fn follows_vowels_at_their_text_positions_and_scales_to_the_audio() {
        let plan = SpeechMouth::new("ÄÉÏÖÜ");
        for i in 0..5 {
            let elapsed = (25 + i as u64 * 86 + 43) * NS_PER_MS;
            let expected = MouthShape::vowel(i, 1.0);
            assert_eq!(plan.sample(elapsed, 0), expected);
            assert_eq!(
                plan.sample(2 * elapsed, 2 * plan.estimated_duration_ns()),
                expected
            );
        }
    }

    #[test]
    fn closes_in_punctuation_and_after_the_last_spoken_character() {
        let plan = SpeechMouth::new("A, E.\nU");
        assert_eq!(sample_ms(&plan, 0), MouthShape::CLOSED);
        assert_eq!(sample_ms(&plan, 180), MouthShape::CLOSED);
        assert_eq!(sample_ms(&plan, 400), MouthShape::CLOSED);
        let duration = plan.estimated_duration_ns();
        assert_eq!(plan.sample(duration - NS_PER_MS, 0), MouthShape::CLOSED);
        assert_eq!(plan.sample(duration, 0), MouthShape::CLOSED);
        assert_eq!(plan.sample(duration * 2, 0), MouthShape::CLOSED);
    }

    #[test]
    fn falls_back_for_words_with_no_latin_vowel_without_inventing_punctuation_motion() {
        let plan = SpeechMouth::new("XML 123 漢字");
        assert_ne!(sample_ms(&plan, 62), MouthShape::CLOSED);
        assert_ne!(sample_ms(&plan, 25 + 3 * 74 + 28 + 37), MouthShape::CLOSED);
        let punctuation = SpeechMouth::new(" …!? ");
        assert_eq!(sample_ms(&punctuation, 62), MouthShape::CLOSED);
    }

    #[test]
    fn blends_continuously_across_a_vowel_boundary() {
        let plan = SpeechMouth::new("ae");
        let boundary = (25 + 86) * NS_PER_MS;
        let at = plan.sample(boundary, 0).weights;
        assert_eq!(at, [0.5, 0.5, 0.0, 0.0, 0.0]);
        for elapsed in [boundary - 1, boundary + 1] {
            for (weight, expected) in plan.sample(elapsed, 0).weights.into_iter().zip(at) {
                assert!((weight - expected).abs() < 1e-6);
            }
        }
        let during_fade = boundary - 12 * NS_PER_MS;
        assert_eq!(
            plan.sample(during_fade, 0),
            plan.sample(during_fade * 4, plan.estimated_duration_ns() * 4),
        );
    }
}
