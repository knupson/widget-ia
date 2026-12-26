// Orden de inserción de los objetos/Map de JS, sin una dependencia adicional.
#[derive(Clone, Debug)]
pub struct OrderedMap<V>(Vec<(String, V)>);
impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<V> OrderedMap<V> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn insert(&mut self, key: String, value: V) {
        if let Some(v) = self.get_mut(&key) {
            *v = value;
        } else {
            self.0.push((key, value));
        }
    }
    pub fn entry(&mut self, key: String) -> Entry<'_, V> {
        Entry { map: self, key }
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.0.iter().map(|(k, v)| (k, v))
    }
    pub fn retain(&mut self, mut f: impl FnMut(&String, &mut V) -> bool) {
        self.0.retain_mut(|(k, v)| f(k, v));
    }
}
pub struct Entry<'a, V> {
    map: &'a mut OrderedMap<V>,
    key: String,
}
impl<'a, V> Entry<'a, V> {
    pub fn or_insert_with(self, f: impl FnOnce() -> V) -> &'a mut V {
        let idx = self
            .map
            .0
            .iter()
            .position(|(k, _)| k == &self.key)
            .unwrap_or_else(|| {
                self.map.0.push((self.key, f()));
                self.map.0.len() - 1
            });
        &mut self.map.0[idx].1
    }
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }
}
impl<'a, V> IntoIterator for &'a OrderedMap<V> {
    type Item = &'a (String, V);
    type IntoIter = std::slice::Iter<'a, (String, V)>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}
