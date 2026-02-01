// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use std::os::fd::AsFd;

/// WASI lacks the APIs needed to detect unsafe overwrites reliably.
/// Return false to keep behavior safe and simple in the sandbox.
pub fn is_unsafe_overwrite<I: AsFd, O: AsFd>(_input: &I, _output: &O) -> bool {
    false
}
