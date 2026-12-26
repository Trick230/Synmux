// Which rows of the list are selected, as click, Ctrl+click, Shift+click and Ctrl+A leave it. `order`
// is the list's ids from top to bottom.

#[derive(Debug, Default)]
pub struct Selection {
    ids: Vec<u64>,
    main: Option<u64>,   // the last clicked: the tabs, the trim and the preview are its
    anchor: Option<u64>, // where a range starts
}

impl Selection {
    pub fn main(&self) -> Option<u64> {
        self.main
    }

    pub fn ids(&self) -> &[u64] {
        &self.ids
    }

    pub fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    pub fn click(&mut self, id: u64) {
        self.set(vec![id]);
    }

    /// These and only these, the first of them the main one.
    pub fn set(&mut self, ids: Vec<u64>) {
        self.main = ids.first().copied();
        self.anchor = self.main;
        self.ids = ids;
    }

    pub fn toggle(&mut self, id: u64) {
        if self.contains(id) {
            self.ids.retain(|&i| i != id);
            if self.main == Some(id) {
                self.main = self.ids.last().copied();
            }
        } else {
            self.ids.push(id);
            self.main = Some(id);
        }
        self.anchor = Some(id);
    }

    /// From the anchor to `id`, which becomes the main one.
    pub fn range(&mut self, order: &[u64], id: u64) {
        let at = |id| order.iter().position(|&i| i == id);
        let Some(to) = at(id) else { return };
        let from = self.anchor.or(self.main).and_then(at).unwrap_or(to);
        self.anchor = Some(order[from]);
        self.ids = order[from.min(to)..=from.max(to)].to_vec();
        self.main = Some(id);
    }

    pub fn all(&mut self, order: &[u64]) {
        self.ids = order.to_vec();
        self.main = self.main.or(order.first().copied());
        self.anchor = self.main;
    }

    /// Forgets the rows that left the list; with none left selected, `next` is.
    pub fn retain(&mut self, order: &[u64], next: Option<u64>) {
        self.ids.retain(|i| order.contains(i));
        if self.main.is_some_and(|m| !order.contains(&m)) {
            self.main = self.ids.last().copied().or(next);
            if let (true, Some(m)) = (self.ids.is_empty(), self.main) {
                self.ids.push(m);
            }
            self.anchor = self.main;
        }
    }

    /// A row read again: the new one takes the old one's place.
    pub fn replace(&mut self, old: u64, new: u64) {
        for i in self.ids.iter_mut().chain(&mut self.main).chain(&mut self.anchor) {
            if *i == old {
                *i = new;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [u64; 5] = [1, 2, 3, 4, 5];

    fn state(s: &Selection) -> (Vec<u64>, Option<u64>) {
        let mut ids = s.ids().to_vec();
        ids.sort();
        (ids, s.main())
    }

    #[test]
    fn clicks_toggles_and_ranges() {
        let mut s = Selection::default();
        s.click(2);
        s.range(&ORDER, 4);
        assert_eq!(state(&s), (vec![2, 3, 4], Some(4)));
        // the range is from the same start again
        s.range(&ORDER, 1);
        assert_eq!(state(&s), (vec![1, 2], Some(1)));
        s.toggle(5);
        assert_eq!(state(&s), (vec![1, 2, 5], Some(5)));
        s.toggle(1);
        assert_eq!(state(&s), (vec![2, 5], Some(5)));
        s.toggle(5);
        assert_eq!(state(&s), (vec![2], Some(2)));
        s.toggle(2);
        assert_eq!(state(&s), (vec![], None));
        s.range(&ORDER, 3);
        assert_eq!(state(&s), (vec![2, 3], Some(3)));
        s.all(&ORDER);
        assert_eq!(state(&s), (ORDER.to_vec(), Some(3)));
    }

    #[test]
    fn rows_that_leave_the_list() {
        let mut s = Selection::default();
        s.set(vec![2, 3, 4]);
        s.retain(&[1, 3, 4, 5], Some(3));
        assert_eq!(state(&s), (vec![3, 4], Some(4)));
        s.retain(&[1, 3, 5], Some(5));
        assert_eq!(state(&s), (vec![3], Some(3)));
        s.retain(&[1, 5], Some(5));
        assert_eq!(state(&s), (vec![5], Some(5)));
        s.replace(5, 9);
        assert_eq!(state(&s), (vec![9], Some(9)));
    }
}
