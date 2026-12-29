//! Кольцевой буфер сэмплов без блокировок: один поток пишет, другой читает. Устройство взято из
//! PatAmigo0/yamusic-rs. Сэмплы лежат в атомиках: порядок им задают `head` и `tail`, поэтому
//! обычные чтения и записи обходятся без `unsafe`.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

/// Индексы разных потоков в разных строках кэша, иначе ядра отнимали бы их друг у друга.
#[repr(align(64))]
#[derive(Default)]
struct Padded(AtomicUsize);

/// Индексы только растут, место в буфере даёт маска.
struct Shared {
    /// Сколько сэмплов держать. Сам буфер больше: его размер округлён до степени двойки.
    limit: usize,
    cells: Box<[AtomicU32]>,
    /// Сколько прочитано. Пишет только читатель.
    head: Padded,
    /// Сколько записано. Пишет только писатель.
    tail: Padded,
}

impl Shared {
    fn len(&self) -> usize {
        // Сначала `head`: он не обгоняет `tail`, прочитанный позже.
        let head = self.head.0.load(Ordering::SeqCst);
        self.tail.0.load(Ordering::SeqCst).wrapping_sub(head)
    }

    /// Две смежные части буфера от `from` (при переходе через край вторая непуста).
    #[inline]
    fn slices(&self, from: usize, count: usize) -> (&[AtomicU32], &[AtomicU32]) {
        let start = from & (self.cells.len() - 1);
        let first = count.min(self.cells.len() - start);
        (&self.cells[start..start + first], &self.cells[..count - first])
    }
}

pub(super) struct Producer(Arc<Shared>);
pub(super) struct Consumer(Arc<Shared>);

/// Буфер на `samples` сэмплов.
pub(super) fn ring(samples: usize) -> (Producer, Consumer) {
    let cells = (0..samples.next_power_of_two()).map(|_| AtomicU32::new(0)).collect();
    let shared = Arc::new(Shared { limit: samples, cells, head: Padded::default(), tail: Padded::default() });
    (Producer(shared.clone()), Consumer(shared))
}

impl Producer {
    pub fn capacity(&self) -> usize {
        self.0.limit
    }

    pub fn free(&self) -> usize {
        self.0.limit - self.0.len()
    }

    /// Место, куда ляжет следующий сэмпл.
    pub fn position(&self) -> usize {
        self.0.tail.0.load(Ordering::Relaxed)
    }

    /// Записать порцию целиком; `false`: места пока нет. Половина порции могла бы оборвать кадр.
    pub fn push(&mut self, samples: &[f32]) -> bool {
        if self.free() < samples.len() {
            return false;
        }
        let tail = self.position();
        let (a, b) = self.0.slices(tail, samples.len());
        let (sa, sb) = samples.split_at(a.len());
        for (cell, &sample) in a.iter().zip(sa) {
            cell.store(sample.to_bits(), Ordering::Relaxed);
        }
        for (cell, &sample) in b.iter().zip(sb) {
            cell.store(sample.to_bits(), Ordering::Relaxed);
        }
        self.0.tail.0.store(tail.wrapping_add(samples.len()), Ordering::SeqCst);
        true
    }
}

impl Consumer {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn free(&self) -> usize {
        self.0.limit - self.len()
    }

    /// Прочитать, сколько есть, но не больше `out`. Возвращает число сэмплов.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        let count = self.len().min(out.len());
        let head = self.0.head.0.load(Ordering::Relaxed);
        let (a, b) = self.0.slices(head, count);
        let (oa, ob) = out[..count].split_at_mut(a.len());
        for (sample, cell) in oa.iter_mut().zip(a) {
            *sample = f32::from_bits(cell.load(Ordering::Relaxed));
        }
        for (sample, cell) in ob.iter_mut().zip(b) {
            *sample = f32::from_bits(cell.load(Ordering::Relaxed));
        }
        self.0.head.0.store(head.wrapping_add(count), Ordering::SeqCst);
        count
    }

    /// Выбросить всё, что записано до `position`. Её даёт [`Producer::position`].
    pub fn skip_to(&mut self, position: usize) {
        self.0.head.0.store(position, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_keep_their_order_across_the_edge_and_skip_drops_the_old_ones() {
        let (mut tx, mut rx) = ring(8);
        let mut out = [0.0; 8];
        assert!(tx.push(&[0.0; 6]));
        assert!(!tx.push(&[1.0; 3]), "порция не делится");
        assert_eq!(rx.pop(&mut out[..6]), 6);
        assert!(tx.push(&[1.0, 2.0, 3.0, 4.0, 5.0]));
        assert_eq!(rx.pop(&mut out), 5);
        assert_eq!(out[..5], [1.0, 2.0, 3.0, 4.0, 5.0]);

        assert!(tx.push(&[9.0; 4]));
        let fresh = tx.position();
        assert!(tx.push(&[7.0; 2]));
        rx.skip_to(fresh);
        assert_eq!((rx.pop(&mut out), out[0], tx.free()), (2, 7.0, 8));
    }

    #[test]
    fn two_threads_pass_every_sample_once() {
        const TOTAL: usize = 200_000;
        let (mut tx, mut rx) = ring(1024);
        let writer = std::thread::spawn(move || {
            let samples: Vec<f32> = (0..TOTAL).map(|n| n as f32).collect();
            for portion in samples.chunks(257) {
                while !tx.push(portion) {
                    std::thread::yield_now();
                }
            }
        });
        let (mut next, mut out) = (0, [0.0; 313]);
        while next < TOTAL {
            let count = rx.pop(&mut out);
            for sample in &out[..count] {
                assert_eq!(*sample, next as f32);
                next += 1;
            }
            if count == 0 {
                std::thread::yield_now();
            }
        }
        writer.join().unwrap();
    }
}
