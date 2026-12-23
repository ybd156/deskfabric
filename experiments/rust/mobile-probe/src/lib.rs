//! JNI bridge compile probe for t14.
//!
//! Demonstrates that a Rust `cdylib` can export `Java_*` entry points that a
//! Kotlin/Java class can load via `System.loadLibrary`. This is the cheapest
//! (but most manual) path for reusing the Rust protocol core on Android.
//!
//! Written against jni 0.22, where a native method receives an FFI-safe
//! `EnvUnowned` and upgrades it via `with_env(...)`; `outcome.resolve::<...>()`
//! converts JNI errors / Rust panics into Java exceptions instead of unwinding
//! across the FFI boundary.

use jni::objects::{JClass, JString};
use jni::EnvUnowned;

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_example_remote_1desktop_NativeBridge_echo<'caller>(
    mut unowned_env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    input: JString<'caller>,
) -> JString<'caller> {
    let outcome = unowned_env.with_env(|env| -> Result<_, jni::errors::Error> {
        let text: String = input.to_string();
        JString::from_str(env, format!("rust-echo:{text}"))
    });
    outcome.resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}
