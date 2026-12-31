//! Services: how features use each other without importing each other's crates. A service is a trait (defined in this
//! crate by the providing feature's plan); a feature registers its implementation, others look it up by the trait.
//!
//! Single services have one provider (a second is a bug, refused). Multi services collect one entry per provider
//! (the tray's status lines, links the player can open).

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::rc::Rc;

/// Why a service couldn't be registered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("two features provide {0}")]
pub struct ServiceError(pub &'static str);

/// The registry, filled during start-up and read for the app's whole run. Main thread only.
#[derive(Default)]
pub struct Services {
    single: HashMap<TypeId, Box<dyn Any>>,
    multi: HashMap<TypeId, Vec<Box<dyn Any>>>,
}

impl Services {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the provider of service `S` (usually a `dyn Trait`).
    ///
    /// # Errors
    /// [`ServiceError`] when `S` already has a provider.
    pub fn provide<S: ?Sized + 'static>(&mut self, service: Rc<S>) -> Result<(), ServiceError> {
        let key = TypeId::of::<Rc<S>>();
        if self.single.contains_key(&key) {
            return Err(ServiceError(type_name::<S>()));
        }
        self.single.insert(key, Box::new(service));
        Ok(())
    }

    /// The provider of service `S`, if a feature in this build provides it.
    #[must_use]
    pub fn get<S: ?Sized + 'static>(&self) -> Option<Rc<S>> {
        self.single
            .get(&TypeId::of::<Rc<S>>())
            .and_then(|b| b.downcast_ref::<Rc<S>>())
            .cloned()
    }

    /// Adds one entry to multi service `S`.
    pub fn provide_many<S: ?Sized + 'static>(&mut self, service: Rc<S>) {
        self.multi
            .entry(TypeId::of::<Rc<S>>())
            .or_default()
            .push(Box::new(service));
    }

    /// Every entry of multi service `S`, in the order the features started.
    #[must_use]
    pub fn all<S: ?Sized + 'static>(&self) -> Vec<Rc<S>> {
        self.multi.get(&TypeId::of::<Rc<S>>()).map_or_else(Vec::new, |list| {
            list.iter().filter_map(|b| b.downcast_ref::<Rc<S>>()).cloned().collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    trait Greeter {
        fn greet(&self) -> String;
    }

    struct English;
    impl Greeter for English {
        fn greet(&self) -> String {
            "hello".to_owned()
        }
    }

    struct French;
    impl Greeter for French {
        fn greet(&self) -> String {
            "bonjour".to_owned()
        }
    }

    trait Other {}

    #[test]
    fn a_feature_finds_another_features_service_by_its_trait() {
        let mut s = Services::new();
        assert!(s.get::<dyn Greeter>().is_none(), "not built: none");
        s.provide::<dyn Greeter>(Rc::new(English)).unwrap();
        assert_eq!(s.get::<dyn Greeter>().map(|g| g.greet()).as_deref(), Some("hello"));
        assert!(s.get::<dyn Other>().is_none());
    }

    #[test]
    fn a_second_provider_of_a_single_service_is_refused() {
        let mut s = Services::new();
        s.provide::<dyn Greeter>(Rc::new(English)).unwrap();
        assert!(s.provide::<dyn Greeter>(Rc::new(French)).is_err());
        assert_eq!(
            s.get::<dyn Greeter>().map(|g| g.greet()).as_deref(),
            Some("hello"),
            "the first stays"
        );
    }

    #[test]
    fn multi_services_collect_every_provider_in_order() {
        let mut s = Services::new();
        assert!(s.all::<dyn Greeter>().is_empty());
        s.provide_many::<dyn Greeter>(Rc::new(English));
        s.provide_many::<dyn Greeter>(Rc::new(French));
        let all: Vec<String> = s.all::<dyn Greeter>().iter().map(|g| g.greet()).collect();
        assert_eq!(all, ["hello", "bonjour"]);
        // Single and multi registrations of one trait don't mix.
        assert!(s.get::<dyn Greeter>().is_none());
    }
}
