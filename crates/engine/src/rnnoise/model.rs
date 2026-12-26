use std::sync::OnceLock;

/// One fully connected layer with float weights, stored one input after the other.
pub(super) struct FloatLayer {
    pub weights: Vec<f32>,
    pub bias: Vec<f32>,
}

/// One layer with 8-bit weights in blocks of eight outputs by four inputs; `blocks` lists, per eight outputs, how many
/// blocks follow and the first input of each.
pub(super) struct IntegerLayer {
    pub weights: Vec<i8>,
    pub blocks: Vec<u16>,
    pub bias: Vec<f32>,
    pub scale: Vec<f32>,
    pub diagonal: Vec<f32>,
    pub inputs: usize,
}

pub(super) struct Model {
    pub conv1: FloatLayer,
    pub conv2: IntegerLayer,
    /// Input and recurrent weights of the three recurrent layers.
    pub gru: [(IntegerLayer, IntegerLayer); 3],
    pub gains: FloatLayer,
    pub voice: FloatLayer,
    pub order: Vec<u16>,
    pub twiddles: Vec<[f32; 2]>,
    pub window: Vec<f32>,
    pub dct: Vec<f32>,
}

pub(super) const CONV1_IN: usize = 65;
pub(super) const CONV1_OUT: usize = 128;
pub(super) const NEURONS: usize = 384;
pub(super) const BANDS: usize = 32;

static DATA: &[u8] = include_bytes!("../../assets/rnnoise/model.bin");

/// The model, unpacked on first use. That first use must not be on an audio thread.
pub(super) fn model() -> &'static Model {
    static MODEL: OnceLock<Model> = OnceLock::new();
    MODEL.get_or_init(|| Reader { data: DATA, at: 8 }.model())
}

/// Reads the arrays in the order the packing script wrote them. The file is part of the program, so anything unexpected
/// is a build mistake and stops with a message; the unit test reads all of it.
struct Reader {
    data: &'static [u8],
    at: usize,
}

impl Reader {
    fn model(mut self) -> Model {
        assert_eq!(&self.data[..8], b"SXRN0002", "unknown model file");
        let conv1 = self.float_layer("conv1", 3 * CONV1_IN, CONV1_OUT);
        let conv2 = {
            let weights = self.bytes("conv2_weights_int8", NEURONS * NEURONS);
            // Every block is present: list them all, so one kernel serves dense and sparse layers.
            let mut blocks = Vec::new();
            for _ in 0..NEURONS / 8 {
                blocks.push((NEURONS / 4) as u16);
                blocks.extend((0..NEURONS / 4).map(|block| (block * 4) as u16));
            }
            self.integer_layer("conv2", weights, blocks, NEURONS, false)
        };
        let gru = std::array::from_fn(|layer| {
            let mut read = |part: &str| {
                let name = format!("gru{}_{part}", layer + 1);
                let weights = self.bytes(&format!("{name}_weights_int8"), 147456);
                let blocks = self.shorts(&format!("{name}_weights_idx"), 4752);
                self.integer_layer(&name, weights, blocks, 3 * NEURONS, part == "recurrent")
            };
            (read("input"), read("recurrent"))
        });
        let gains = self.float_layer("dense_out", NEURONS, BANDS);
        let voice = self.float_layer("vad_dense", NEURONS, 1);
        let order = self.shorts("fft_bitrev", 960);
        assert!(order.iter().all(|&at| at < 960));
        let twiddles = self.floats("fft_twiddles", 1920).as_chunks().0.into();
        let window = self.floats("half_window", 480);
        let dct = self.floats("dct_table", BANDS * BANDS);
        assert_eq!(self.at, self.data.len(), "the model file is longer than expected");
        Model { conv1, conv2, gru, gains, voice, order, twiddles, window, dct }
    }

    fn float_layer(&mut self, name: &str, inputs: usize, outputs: usize) -> FloatLayer {
        FloatLayer {
            weights: self.floats(&format!("{name}_weights_float"), inputs * outputs),
            bias: self.floats(&format!("{name}_bias"), outputs),
        }
    }

    fn integer_layer(&mut self, name: &str, weights: Vec<i8>, blocks: Vec<u16>, outputs: usize, diagonal: bool) -> IntegerLayer {
        // The vector kernel reads through these positions without bounds checks, so they are proven here, once.
        let (mut at, mut used) = (0, 0);
        for _ in 0..outputs / 8 {
            let count = usize::from(blocks[at]);
            assert!(blocks[at + 1..=at + count].iter().all(|&input| usize::from(input) + 4 <= NEURONS), "{name}: input out of range");
            at += count + 1;
            used += count;
        }
        assert!(at == blocks.len() && used * 32 == weights.len(), "{name}: blocks and weights differ");
        IntegerLayer {
            weights,
            blocks,
            bias: self.floats(&format!("{name}_subias"), outputs),
            scale: self.floats(&format!("{name}_scale"), outputs),
            diagonal: if diagonal { self.floats(&format!("{name}_weights_diag"), outputs) } else { Vec::new() },
            inputs: NEURONS,
        }
    }

    fn floats(&mut self, name: &str, count: usize) -> Vec<f32> {
        self.record(name, 0, count, 4).as_chunks::<4>().0.iter().map(|bytes| f32::from_le_bytes(*bytes)).collect()
    }

    fn bytes(&mut self, name: &str, count: usize) -> Vec<i8> {
        self.record(name, 1, count, 1).iter().map(|&byte| byte.cast_signed()).collect()
    }

    fn shorts(&mut self, name: &str, count: usize) -> Vec<u16> {
        self.record(name, 2, count, 2).as_chunks::<2>().0.iter().map(|bytes| u16::from_le_bytes(*bytes)).collect()
    }

    fn record(&mut self, name: &str, kind: u8, count: usize, size: usize) -> &'static [u8] {
        let length = usize::from(self.take(1)[0]);
        let found = self.take(length);
        assert_eq!(found, name.as_bytes(), "unexpected array {}", String::from_utf8_lossy(found));
        assert_eq!(self.take(1)[0], kind, "{name}: unexpected type");
        let stored = u32::from_le_bytes(self.take(4).try_into().expect("four bytes"));
        assert_eq!(stored as usize, count, "{name}: unexpected length");
        self.at = self.at.next_multiple_of(4);
        self.take(count * size)
    }

    fn take(&mut self, count: usize) -> &'static [u8] {
        let part = &self.data[self.at..self.at + count];
        self.at += count;
        part
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_model_unpacks() {
        let model = model();
        assert_eq!(model.conv1.weights.len(), 24960);
        assert_eq!(model.gru[2].1.diagonal.len(), 1152);
        assert_eq!(model.voice.bias.len(), 1);
        assert_eq!(model.twiddles[0], [1.0, 0.0]);
    }

    #[test]
    fn no_pair_of_weights_can_overflow_the_vector_kernel() {
        // The kernel adds two products of an input (0..=254) and a weight in 16 bits.
        let model = model();
        let layers = std::iter::once(&model.conv2).chain(model.gru.iter().flat_map(|(input, recurrent)| [input, recurrent]));
        for layer in layers {
            for &[a, b] in layer.weights.as_chunks().0 {
                let (a, b) = (i32::from(a), i32::from(b));
                assert!(254 * (a.max(0) + b.max(0)) <= 32767 && 254 * (a.min(0) + b.min(0)) >= -32768, "{a} and {b}");
            }
        }
    }
}
