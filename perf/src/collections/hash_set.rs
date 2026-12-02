use std::{
    collections::{HashSet, hash_set::IntoIter},
    hash::{BuildHasher, Hash},
    iter::Chain,
};

pub trait HashSetExt<T, S> {
    fn difference_owned(self, other: HashSet<T, S>) -> DifferenceOwned<T, S>;
    fn union_owned(self, other: HashSet<T, S>) -> UnionOwned<T, S>;
}

impl<T, S> HashSetExt<T, S> for HashSet<T, S>
where
    T: Eq + Hash,
    S: BuildHasher,
{
    fn difference_owned(self, other: HashSet<T, S>) -> DifferenceOwned<T, S> {
        DifferenceOwned {
            into_iter: self.into_iter(),
            other,
        }
    }

    fn union_owned(self, other: HashSet<T, S>) -> UnionOwned<T, S> {
        if self.len() >= other.len() {
            UnionOwned {
                iter: self.into_iter().chain(other.difference_owned(self)),
            }
        } else {
            UnionOwned {
                iter: other.into_iter().chain(self.difference_owned(other)),
            }
        }
    }
}

pub struct DifferenceOwned<T, S> {
    into_iter: IntoIter<T>,
    other: HashSet<T, S>,
}

impl<T, S> Iterator for DifferenceOwned<T, S>
where
    T: Eq + Hash,
    S: BuildHasher,
{
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let elt = self.into_iter.next()?;
            if !self.other.contains(&elt) {
                return Some(elt);
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let (lower, upper) = self.into_iter.size_hint();
        (lower.saturating_sub(self.other.len()), upper)
    }

    #[inline]
    fn fold<B, F>(self, init: B, mut f: F) -> B
    where
        Self: Sized,
        F: FnMut(B, Self::Item) -> B,
    {
        self.into_iter.fold(init, |acc, elt| {
            if self.other.contains(&elt) {
                acc
            } else {
                f(acc, elt)
            }
        })
    }
}

pub struct UnionOwned<T, S> {
    into_iter: IntoIter<T>,
    other HashSet<T, S>,
    // iter: Chain<IntoIter<T>, DifferenceOwned<T, S>>,
}

impl<T, S> Iterator for UnionOwned<T, S>
where
    T: Eq + Hash,
    S: BuildHasher,
{
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(elt) = self.into_iter.next() {
            return Some(elt)
        }
        loop {
            
        }
        self.iter.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }

    #[inline]
    fn fold<B, F>(self, init: B, f: F) -> B
    where
        Self: Sized,
        F: FnMut(B, Self::Item) -> B,
    {
        self.iter.fold(init, f)
    }
}
