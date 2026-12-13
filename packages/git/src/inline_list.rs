//! The common graph lane and file groups fit in two inline slots.
//! Groups retain insertion order and spill to a Vec on the third item.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum InlineList<T> {
    #[default]
    Empty,
    One(T),
    Pair([T; 2]),
    Many(Vec<T>),
}

impl<T: Copy> InlineList<T> {
    pub(super) fn as_slice(&self) -> &[T] {
        match self {
            Self::Empty => &[],
            Self::One(item) => std::slice::from_ref(item),
            Self::Pair(pair) => pair,
            Self::Many(items) => items,
        }
    }

    pub(super) fn push(&mut self, item: T) {
        match self {
            Self::Empty => *self = Self::One(item),
            Self::One(first) => *self = Self::Pair([*first, item]),
            Self::Pair([first, second]) => {
                let mut items = Vec::with_capacity(4);
                items.extend([*first, *second, item]);
                *self = Self::Many(items);
            }
            Self::Many(items) => items.push(item),
        }
    }
}
