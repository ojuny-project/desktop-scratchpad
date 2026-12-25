use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(u64);

impl NodeId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "node:{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StructureId(NodeId);

impl StructureId {
    pub const fn new(raw: u64) -> Self {
        Self(NodeId::new(raw))
    }

    pub const fn from_node(node: NodeId) -> Self {
        Self(node)
    }

    pub const fn root_node(self) -> NodeId {
        self.0
    }

    pub const fn raw(self) -> u64 {
        self.0.raw()
    }
}

impl fmt::Display for StructureId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "structure:{}", self.0.raw())
    }
}

#[derive(Clone, Debug)]
pub struct IdGenerator {
    next_node: u64,
}

impl IdGenerator {
    pub const fn new() -> Self {
        Self { next_node: 1 }
    }

    pub fn next_node(&mut self) -> NodeId {
        let id = NodeId::new(self.next_node);
        self.next_node = self.next_node.saturating_add(1);
        id
    }

    pub fn next_structure_for(&self, root: NodeId) -> StructureId {
        StructureId::from_node(root)
    }
}

impl Default for IdGenerator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_ids_are_unique_and_stably_ordered() {
        let mut generator = IdGenerator::new();
        let first = generator.next_node();
        let second = generator.next_node();
        assert_ne!(first, second);
        assert!(first < second);
        assert_eq!(first.raw(), 1);
        assert_eq!(second.raw(), 2);
    }

    #[test]
    fn structure_id_follows_its_root_node_order() {
        let first = NodeId::new(4);
        let second = NodeId::new(9);
        let first_structure = StructureId::from_node(first);
        let second_structure = StructureId::from_node(second);
        assert_eq!(first_structure.root_node(), first);
        assert_eq!(second_structure.root_node(), second);
        assert!(first_structure < second_structure);
    }
}
