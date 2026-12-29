use std::hash::Hash;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Seq<T, const N: usize> {
    items: [T; N],
    len: u8,
}

impl<T: Copy + Default + PartialEq, const N: usize> Default for Seq<T, N> {
    fn default() -> Self {
        Self {
            items: [T::default(); N],
            len: 0,
        }
    }
}

impl<T: Copy + Default + PartialEq, const N: usize> Seq<T, N> {
    pub fn of(items: &[T]) -> Self {
        items.iter().copied().collect()
    }

    pub fn push(&mut self, item: T) {
        let at = usize::from(self.len);
        assert!(at < N, "a queue outgrew its {N} places");
        self.items[at] = item;
        self.len += 1;
    }

    pub fn pop(&mut self) -> Option<T> {
        let head = self.first()?;
        self.remove(0);
        Some(head)
    }

    pub fn remove(&mut self, at: usize) {
        let len = self.len();
        assert!(at < len, "no item {at} in a queue of {len}");
        self.items.copy_within(at + 1..len, at);
        self.items[len - 1] = T::default();
        self.len -= 1;
    }

    pub fn retain(&mut self, keep: impl Fn(&T) -> bool) {
        *self = self.iter().copied().filter(|item| keep(item)).collect();
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn first(&self) -> Option<T> {
        self.as_slice().first().copied()
    }

    pub fn last(&self) -> Option<T> {
        self.as_slice().last().copied()
    }

    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn has(&self, item: &T) -> bool {
        self.as_slice().contains(item)
    }

    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len()]
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        let len = self.len();
        &mut self.items[..len]
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.as_slice().iter()
    }
}

impl<T: Copy + Default + PartialEq, const N: usize> FromIterator<T> for Seq<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        items.into_iter().fold(Self::default(), |mut seq, item| {
            seq.push(item);
            seq
        })
    }
}

impl<T: Copy + Default + PartialEq, const N: usize> Extend<T> for Seq<T, N> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, items: I) {
        items.into_iter().for_each(|item| self.push(item));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Set(u32);

impl Set {
    pub const EMPTY: Self = Self(0);

    pub fn of(items: &[u8]) -> Self {
        items.iter().copied().collect()
    }

    pub fn has(self, item: u8) -> bool {
        self.0 >> item & 1 == 1
    }

    pub fn insert(&mut self, item: u8) {
        self.0 |= 1 << item;
    }

    pub fn remove(&mut self, item: u8) {
        self.0 &= !(1 << item);
    }

    pub fn with(self, item: u8) -> Self {
        Self(self.0 | 1 << item)
    }

    pub fn without(self, item: u8) -> Self {
        Self(self.0 & !(1 << item))
    }

    pub fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub fn minus(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub fn within(self, other: Self) -> bool {
        self.minus(other).is_empty()
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    pub fn min(self) -> Option<u8> {
        self.iter().next()
    }

    pub fn max(self) -> Option<u8> {
        self.iter().last()
    }

    pub fn iter(self) -> impl Iterator<Item = u8> {
        (0..32).filter(move |item| self.has(*item))
    }

    pub fn subsets(self) -> impl Iterator<Item = Self> {
        (0..=self.0)
            .filter(move |bits| bits & !self.0 == 0)
            .map(Self)
    }
}

impl FromIterator<u8> for Set {
    fn from_iter<I: IntoIterator<Item = u8>>(items: I) -> Self {
        items.into_iter().fold(Self::EMPTY, Self::with)
    }
}
