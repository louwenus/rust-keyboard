//! This module defines the keymap structure and the `CustomKey` trait for handling custom key behaviors.
//! It provides the foundation for defining and managing keyboard layers and key actions.

use keyboard_macros::key;

use crate::{
    Keyboard, OmkKeyboard, PrivateConfig,
    primitive::{IndexByValue, progmem::ProgmemRef},
    usb::{
        add_consumer_code, clear_consumer_code,
        events::{add_code, remove_code},
    },
};

/// A trait for defining custom key behaviors.
///
/// This trait allows implementing custom actions for keys when they are pressed or released.
pub trait CustomKey<User: Keyboard>: Send + Sync {
    /// Called when the key is pressed. By default, it delegates to `on_pressed`.
    ///
    /// `key_actual_layer` is the layer the pressed key was resolved on, so a
    /// key that delegates to the layer below can keep decrementing instead of
    /// re-reading the current keyboard layer (which would recurse forever on a
    /// transparent chain).
    #[inline(always)]
    fn complete_on_pressed(
        &self,
        keyboard: &mut OmkKeyboard<User>,
        _row: u8,
        _column: u8,
        _key_actual_layer: u8,
    ) {
        self.on_pressed(keyboard);
    }

    /// Defines the action to perform when the key is pressed.
    fn on_pressed(&self, _keyboard: &mut OmkKeyboard<User>) {}

    /// Called when the key is released. By default, it delegates to `on_released`.
    #[inline(always)]
    fn complete_on_released(
        &self,
        keyboard: &mut OmkKeyboard<User>,
        _row: u8,
        _column: u8,
        _key_actual_layer: u8,
    ) {
        self.on_released(keyboard);
    }

    /// Defines the action to perform when the key is released.
    fn on_released(&self, _keyboard: &mut OmkKeyboard<User>) {}
}

/// Represents a basic key with a predefined keycode.
pub struct Key(pub u8);

#[key]
impl<User: Keyboard> Key {
    /// Adds the keycode to the USB report when the key is pressed.
    fn on_pressed(&self, _keyboard: &mut OmkKeyboard<User>) {
        add_code(self.0);
    }

    /// Removes the keycode from the USB report when the key is released.
    fn on_released(&self, _keyboard: &mut OmkKeyboard<User>) {
        remove_code(self.0);
    }
}

/// Represents a consumer key with a predefined keycode.
pub struct ConsumerKey(pub u16);

#[key]
impl<User: Keyboard> ConsumerKey {
    /// Adds the keycode to the USB report when the key is pressed.
    fn on_pressed(&self, _keyboard: &mut OmkKeyboard<User>) {
        add_consumer_code(self.0);
    }

    /// Removes the keycode from the USB report when the key is released.
    fn on_released(&self, _keyboard: &mut OmkKeyboard<User>) {
        clear_consumer_code();
    }
}

/// A position inside the keymap.
///
/// `layer` is the layer index, `row` and `col` are the logical matrix
/// coordinates (as used by [`OmkKeyboard::key_pressed`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyPos {
    pub layer: usize,
    pub row: usize,
    pub col: usize,
}

/// Compile-time access to the other keys of the keymap.
///
/// A [`KeyConfig`] implementation receives a `&C` where `C: KeyContext<User>`.
/// It can use [`KeyContext::check_key`] to run the configuration check of any
/// key of the keymap, optionally with a different logical position. This is how
/// a transparent key can ask the key it shadows to validate itself.
///
/// This trait is only ever used during const evaluation. It is implemented by
/// code generated around the keymap definition, and therefore never exists at
/// runtime.
pub const trait KeyContext<User: Keyboard> {
    /// Run the configuration check of the key located at `at`.
    ///
    /// `logical` is the position that will be reported to the checked key as
    /// its own position. It is usually the position passed to the current
    /// key's `config_check`, which allows a key to check another key "as if it
    /// were at my place".
    fn check_key(&self, at: KeyPos, logical: KeyPos) -> Result<(), &'static str>;
}

/// Compile-time configuration validation for a key.
///
/// This is deliberately a *different* trait than [`CustomKey`]: `CustomKey` is
/// used through trait objects (`&dyn CustomKey<User>`) and dynamic dispatch is
/// not available during const evaluation. Implementing this trait is still
/// simple: the default implementation is a no-op, so most keys only need
/// `const impl<User: Keyboard> KeyConfig<User> for MyKey {}`, or simply
/// `#[key] pub struct MyKey;` (see the `key` attribute macro).
///
/// A key that has something to validate overrides `config_check`:
///
/// ```rust,ignore
/// const impl<User: Keyboard> KeyConfig<User> for MyKey {
///     fn config_check<C: [const] KeyContext<User>>(
///         &self,
///         ctx: &C,
///         pos: KeyPos,
///     ) -> Result<(), &'static str> {
///         // Validate myself, then maybe ask another key to validate itself:
///         // here the key on the previous layer, at the same position.
///         let previous_layer = pos.layer.saturating_sub(1);
///         ctx.check_key(KeyPos { layer: previous_layer, ..pos }, pos)
///     }
/// }
/// ```
///
/// The `?` operator can be used inside `config_check` if the implementing
/// crate enables `#![feature(const_try)]`.
pub const trait KeyConfig<User: Keyboard> {
    /// Validate this key. Return `Err(message)` to make the keymap fail to
    /// compile; `message` is reported together with the keymap entry location.
    fn config_check<C: [const] KeyContext<User>>(
        &self,
        _ctx: &C,
        _pos: KeyPos,
    ) -> Result<(), &'static str> {
        Ok(())
    }
}

/// Run the configuration check of `key`.
///
/// This is the monomorphic entry point used by the code generated for the
/// keymap: because the concrete key type is known here, the const-evaluator can
/// perform static dispatch (trait objects and function pointers cannot be
/// called in const contexts).
pub const fn run_config_check<User, K, C>(key: &K, ctx: &C, pos: KeyPos) -> Result<(), &'static str>
where
    User: Keyboard,
    K: [const] KeyConfig<User>,
    C: [const] KeyContext<User>,
{
    key.config_check(ctx, pos)
}

/// Convert a flat index inside one layer of the keymap to a [`KeyPos`].
///
/// The flat layout is the one accepted by [`Keymap`]: rows of both hands are
/// interleaved (`MATRIX_COLUMNS` entries for the left hand, then
/// `MATRIX_COLUMNS` entries for the right hand).
#[must_use]
pub const fn pos_of_index<User: Keyboard>(layer: usize, index: usize) -> KeyPos {
    let per_row = User::MATRIX_COLUMNS * 2;
    let row_in_hand = index / per_row;
    let within_row = index % per_row;
    let (row, col) = if within_row < User::MATRIX_COLUMNS {
        (row_in_hand, within_row)
    } else {
        (
            row_in_hand + User::ROWS_PER_HAND,
            within_row - User::MATRIX_COLUMNS,
        )
    };
    KeyPos { layer, row, col }
}

/// Convert a [`KeyPos`] to its flat index inside one layer.
///
/// Returns `None` if the position is outside the matrix.
#[must_use]
pub const fn index_within_layer<User: Keyboard>(pos: KeyPos) -> Option<usize> {
    if pos.row >= User::MATRIX_ROWS || pos.col >= User::MATRIX_COLUMNS {
        return None;
    }
    let row_in_hand = pos.row % User::ROWS_PER_HAND;
    let half_offset = if pos.row >= User::ROWS_PER_HAND {
        User::MATRIX_COLUMNS
    } else {
        0
    };
    Some(row_in_hand * (User::MATRIX_COLUMNS * 2) + pos.col + half_offset)
}

/// Represents a single layer in the keymap.
///
/// Each layer is a flat "2D" array of custom keys.
pub type Layer<User> = [&'static dyn CustomKey<User>; <User as PrivateConfig>::MATRIX_KEYS_COUNT];

/// Marker proving that a keymap went through the compile-time configuration
/// check.
///
/// It is deliberately impossible to build one safely: the only safe way to get
/// a [`Keymap`] is through the `#[keymap]` attribute, which runs
/// [`KeyConfig::config_check`] on every entry. Using [`Self::new_unchecked`]
/// (or [`Keymap::new_unchecked`]) requires `unsafe` and explicitly bypasses the
/// validation.
pub struct ConfigValidated(());

impl ConfigValidated {
    /// Build the marker without running the configuration check.
    ///
    /// # Safety
    ///
    /// The caller must have checked every key of the keymap, or must accept
    /// that an invalid configuration can reach the firmware.
    #[must_use]
    pub const unsafe fn new_unchecked() -> Self {
        Self(())
    }
}

/// Represents the entire keymap, consisting of multiple layers.
///
/// This is a thin wrapper around the layers array with a [`ConfigValidated`]
/// marker. The marker makes the plain array no longer directly assignable to a
/// `Keymap`, so a keymap has to go through the `#[keymap]` macro (or an
/// explicit `unsafe` construction).
#[repr(transparent)]
pub struct Keymap<User: Keyboard> {
    layers: [Layer<User>; <User as Keyboard>::LAYER_COUNT],
    _validated: ConfigValidated,
}

impl<User: Keyboard> Keymap<User> {
    /// Build a keymap without running the configuration check.
    ///
    /// # Safety
    ///
    /// The caller must ensure that every key in `layers` passes its
    /// [`KeyConfig::config_check`]. Prefer the `#[keymap]` attribute, which
    /// does this automatically.
    #[must_use]
    pub const unsafe fn new_unchecked(
        layers: [Layer<User>; <User as Keyboard>::LAYER_COUNT],
    ) -> Self {
        Self {
            layers,
            // SAFETY: forwarded from the caller.
            _validated: unsafe { ConfigValidated::new_unchecked() },
        }
    }
}

/// Exposes the `User` type of a [`Keymap`].
///
/// This lets the `#[keymap]` macro recover the keyboard type even when the
/// static uses a type alias.
pub trait KeymapUser {
    type User: Keyboard;
}

impl<User: Keyboard> KeymapUser for Keymap<User> {
    type User = User;
}

impl<User: Keyboard> IndexByValue<usize> for ProgmemRef<Keymap<User>> {
    type Data = ProgmemRef<Layer<User>>;

    #[inline(always)]
    fn at(&self, index: usize) -> Self::Data {
        assert!(index < User::LAYER_COUNT);
        // `Keymap` is `repr(transparent)` over its layers array, so this
        // pointer cast addresses the same layout.
        let ptr = self
            .as_ptr()
            .address()
            .cast::<Layer<User>>()
            .wrapping_add(index);
        unsafe { ProgmemRef::new(ptr) }
    }
}
