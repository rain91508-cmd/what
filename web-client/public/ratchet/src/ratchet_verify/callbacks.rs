//! Callbacks (uvm_callback): registered hooks invoked at defined
//! points, in registration order. A variation slot (G2): tests
//! inject error injection / extra checking without subclassing.

use std::cell::RefCell;
use std::rc::Rc;

type Callback<T> = Box<dyn FnMut(&T)>;

pub struct CallbackList<T> {
    callbacks: Vec<Callback<T>>,
}

impl<T> Default for CallbackList<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> CallbackList<T> {
    pub fn new() -> Self {
        CallbackList {
            callbacks: Vec::new(),
        }
    }

    pub fn add(&mut self, callback: impl FnMut(&T) + 'static) {
        self.callbacks.push(Box::new(callback));
    }

    pub fn invoke(&mut self, item: &T) {
        for callback in &mut self.callbacks {
            callback(item);
        }
    }

    pub fn len(&self) -> usize {
        self.callbacks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.callbacks.is_empty()
    }
}

/// Shared callback list for hooks registered from several places.
pub type SharedCallbacks<T> = Rc<RefCell<CallbackList<T>>>;

pub fn shared_callbacks<T>() -> SharedCallbacks<T> {
    Rc::new(RefCell::new(CallbackList::new()))
}
