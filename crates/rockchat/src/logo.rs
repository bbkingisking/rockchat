//! Server logos: a WebAssembly module that, given a moment in its loop,
//! returns the polygons to paint. This is where the rules are: [`Logo::load`]
//! checks a module against every one, [`Logo::frame`] runs it under the
//! limits and checks what it returns.
//!
//! No drawing here, nor GPUI: a [`Frame`] is polygons in a unit square, for
//! `server_logo.rs` to paint.

use std::fmt;

use wasmi::{
    Config, Engine, ExternType, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TrapCode, TypedFunc,
};

/// The version of the spec this follows.
pub const VERSION: u32 = 1;
/// The largest module, in bytes.
pub const MAX_FILE: usize = 256 * 1024;
/// The most memory a logo may have, in bytes, at any time.
pub const MAX_MEMORY: usize = 512 * 1024;
/// The longest loop, in seconds.
pub const MAX_LENGTH: f32 = 60.;
/// The work allowed for setting up (instantiating, `logo_version` and
/// `logo_length` together), and for each frame.
pub const FUEL: u64 = 10_000_000;
pub const MAX_POLYGONS: usize = 1024;
pub const MAX_POINTS_PER_POLYGON: usize = 1024;
pub const MAX_POINTS: usize = 16384;

/// Why a logo was refused, or stopped.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// More than [`MAX_FILE`] bytes.
    TooBig(usize),
    /// Not a WebAssembly module wasmi accepts.
    Invalid(String),
    /// It imports something (named here); logos may import nothing.
    Imports(String),
    /// No memory exported as `memory`.
    NoMemory,
    /// More memory than [`MAX_MEMORY`] from the start.
    MemoryTooBig(u64),
    /// An export the spec needs is missing or of another type.
    MissingExport(&'static str, String),
    /// A version this doesn't know.
    Version(u32),
    /// A length outside 0 to [`MAX_LENGTH`].
    Length(f32),
    /// It used up its fuel.
    OutOfFuel,
    /// It failed: a trap, or memory it couldn't grow.
    Trap(String),
    /// What it returned isn't a frame by the spec.
    BadFrame(String),
    /// It failed before, so it isn't run again.
    Broken,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooBig(size) => write!(f, "{size} bytes, more than {MAX_FILE}"),
            Error::Invalid(error) => write!(f, "{error}"),
            Error::Imports(what) => write!(f, "imports {what}; a logo may import nothing"),
            Error::NoMemory => write!(f, "exports no memory named `memory`"),
            Error::MemoryTooBig(bytes) => {
                write!(
                    f,
                    "starts with {bytes} bytes of memory, more than {MAX_MEMORY}"
                )
            }
            Error::MissingExport(name, why) => write!(f, "`{name}`: {why}"),
            Error::Version(version) => write!(f, "spec version {version}; this knows {VERSION}"),
            Error::Length(length) => write!(f, "a loop of {length} s, not 0 to {MAX_LENGTH}"),
            Error::OutOfFuel => write!(f, "used up its fuel ({FUEL})"),
            Error::Trap(error) => write!(f, "failed: {error}"),
            Error::BadFrame(why) => write!(f, "returned a bad frame: {why}"),
            Error::Broken => write!(f, "failed before"),
        }
    }
}

impl std::error::Error for Error {}

/// One frame: polygons back to front, in a unit square, (0, 0) top left.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub polygons: Vec<Polygon>,
}

/// A filled polygon (even-odd), closed.
#[derive(Debug, Clone, PartialEq)]
pub struct Polygon {
    /// 0xRRGGBBAA.
    pub color: u32,
    pub points: Vec<[f32; 2]>,
}

/// A loaded logo, checked and ready to draw. Running one is cheap: well
/// under a millisecond a frame, and half a megabyte at most.
pub struct Logo {
    store: Store<StoreLimits>,
    memory: Memory,
    frame: TypedFunc<(f32, u32), u32>,
    length: f32,
    broken: bool,
}

impl Logo {
    /// Checks `bytes` against the spec and sets the logo up. The work this
    /// does is limited too: a module can't hang it.
    pub fn load(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_FILE {
            return Err(Error::TooBig(bytes.len()));
        }
        if !bytes.starts_with(b"\0asm") {
            return Err(Error::Invalid("not a WebAssembly file".into()));
        }
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(|e| Error::Invalid(first_line(&e)))?;

        if let Some(import) = module.imports().next() {
            return Err(Error::Imports(format!(
                "{}::{}",
                import.module(),
                import.name()
            )));
        }
        let memory_type = module
            .exports()
            .find(|export| export.name() == "memory")
            .and_then(|export| match export.ty() {
                ExternType::Memory(memory) => Some(*memory),
                _ => None,
            })
            .ok_or(Error::NoMemory)?;
        let starts_with = memory_type.minimum().saturating_mul(65536);
        if starts_with > MAX_MEMORY as u64 {
            return Err(Error::MemoryTooBig(starts_with));
        }

        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY)
            .memories(1)
            .tables(1)
            .instances(1)
            .build();
        let mut store = Store::new(&engine, limits);
        store.limiter(|limits| limits);
        store
            .set_fuel(FUEL)
            .map_err(|e| Error::Invalid(e.to_string()))?;

        let instance = Linker::new(&engine)
            .instantiate_and_start(&mut store, &module)
            .map_err(failure)?;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or(Error::NoMemory)?;
        let version = instance
            .get_typed_func::<(), u32>(&store, "logo_version")
            .map_err(|e| Error::MissingExport("logo_version", e.to_string()))?
            .call(&mut store, ())
            .map_err(failure)?;
        if version != VERSION {
            return Err(Error::Version(version));
        }
        let length = instance
            .get_typed_func::<(), f32>(&store, "logo_length")
            .map_err(|e| Error::MissingExport("logo_length", e.to_string()))?
            .call(&mut store, ())
            .map_err(failure)?;
        if !(0. ..=MAX_LENGTH).contains(&length) {
            return Err(Error::Length(length));
        }
        let frame = instance
            .get_typed_func::<(f32, u32), u32>(&store, "logo_frame")
            .map_err(|e| Error::MissingExport("logo_frame", e.to_string()))?;
        Ok(Self {
            store,
            memory,
            frame,
            length,
            broken: false,
        })
    }

    /// The loop's length in seconds; 0 for a still logo.
    pub fn length(&self) -> f32 {
        self.length
    }

    /// Whether it has failed: it isn't run again.
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// The frame at `t` seconds (taken within the loop; 0 is the resting
    /// frame) on `background` (0xRRGGBB). On any failure the logo is broken
    /// from then on.
    pub fn frame(&mut self, t: f32, background: u32) -> Result<Frame, Error> {
        if self.broken {
            return Err(Error::Broken);
        }
        let result = self.run(t, background);
        if result.is_err() {
            self.broken = true;
        }
        result
    }

    /// The logo's memory now, in bytes: for the tests' checks of the limit.
    #[cfg(test)]
    pub fn memory_size(&self) -> usize {
        self.memory.data(&self.store).len()
    }

    fn run(&mut self, t: f32, background: u32) -> Result<Frame, Error> {
        let t = if self.length > 0. && t.is_finite() {
            t.rem_euclid(self.length)
        } else {
            0.
        };
        self.store
            .set_fuel(FUEL)
            .map_err(|e| Error::Trap(e.to_string()))?;
        let at = self
            .frame
            .call(&mut self.store, (t, background & 0xff_ffff))
            .map_err(failure)?;
        read_frame(self.memory.data(&self.store), at as usize)
    }
}

/// An error's first line: wasmi's can go on to show where, at length.
fn first_line(error: &impl fmt::Display) -> String {
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn failure(error: wasmi::Error) -> Error {
    if error.as_trap_code() == Some(TrapCode::OutOfFuel) {
        Error::OutOfFuel
    } else {
        Error::Trap(first_line(&error))
    }
}

/// Reads a frame at `at` in `memory`, checking every bound and limit.
fn read_frame(memory: &[u8], at: usize) -> Result<Frame, Error> {
    let bad = |why: String| Error::BadFrame(why);
    if !at.is_multiple_of(4) {
        return Err(bad(format!("at {at}, not 4-byte aligned")));
    }
    let mut at = at;
    let mut word = || -> Result<u32, Error> {
        let bytes = at
            .checked_add(4)
            .and_then(|end| memory.get(at..end))
            .ok_or_else(|| bad(format!("runs past the end of memory at {at}")))?;
        at += 4;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let count = word()? as usize;
    if count > MAX_POLYGONS {
        return Err(bad(format!("{count} polygons, more than {MAX_POLYGONS}")));
    }
    let mut polygons = Vec::with_capacity(count);
    let mut total = 0;
    for index in 0..count {
        let color = word()?;
        let points = word()? as usize;
        if !(3..=MAX_POINTS_PER_POLYGON).contains(&points) {
            return Err(bad(format!(
                "polygon {index} has {points} points, not 3 to {MAX_POINTS_PER_POLYGON}"
            )));
        }
        total += points;
        if total > MAX_POINTS {
            return Err(bad(format!("more than {MAX_POINTS} points")));
        }
        let mut list = Vec::with_capacity(points);
        for _ in 0..points {
            let x = f32::from_bits(word()?);
            let y = f32::from_bits(word()?);
            if !x.is_finite() || !y.is_finite() {
                return Err(bad(format!(
                    "polygon {index} has a point that isn't a number"
                )));
            }
            list.push([x, y]);
        }
        polygons.push(Polygon {
            color,
            points: list,
        });
    }
    Ok(Frame { polygons })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A logo in WebAssembly's text format: memory of `pages`, a `length`,
    /// and `logo_frame` as given (default: one red triangle, at 0).
    fn logo(pages: u32, length: &str, frame: &str) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module
                (memory (export "memory") {pages})
                ;; One red triangle: (0.5, 0), (1, 1), (0, 1).
                (data (i32.const 0)
                    "\01\00\00\00"
                    "\ff\00\00\ff" "\03\00\00\00"
                    "\00\00\00\3f" "\00\00\00\00"
                    "\00\00\80\3f" "\00\00\80\3f"
                    "\00\00\00\00" "\00\00\80\3f")
                (func (export "logo_version") (result i32) i32.const 1)
                (func (export "logo_length") (result f32) {length})
                (func (export "logo_frame") (param f32 i32) (result i32) {frame})
            )"#
        ))
        .unwrap()
    }

    fn logo_unaligned() -> Vec<u8> {
        logo(1, "f32.const 2", "i32.const 2")
    }

    fn triangle() -> Vec<u8> {
        logo(1, "f32.const 2", "i32.const 0")
    }

    #[test]
    fn draws_a_triangle() {
        let mut logo = Logo::load(&triangle()).unwrap();
        assert_eq!(logo.length(), 2.);
        let frame = logo.frame(0., 0x1a1a1a).unwrap();
        assert_eq!(
            frame.polygons,
            [Polygon {
                color: 0xff0000ff,
                points: vec![[0.5, 0.], [1., 1.], [0., 1.]],
            }]
        );
        assert!(logo.memory_size() <= MAX_MEMORY);
    }

    /// The spec's minimal logo, as given to logo makers: a red square with
    /// a square hole, which takes the background's colour.
    const SPEC_EXAMPLE: &str = r#"(module
  (memory (export "memory") 1)

  (data (i32.const 0)
    "\02\00\00\00"                 ;; 2 polygons
    ;; The square: red, opaque (0xff0000ff), 4 points.
    "\ff\00\00\ff" "\04\00\00\00"
    "\00\00\00\00" "\00\00\00\00"  ;; (0, 0)
    "\00\00\80\3f" "\00\00\00\00"  ;; (1, 0)
    "\00\00\80\3f" "\00\00\80\3f"  ;; (1, 1)
    "\00\00\00\00" "\00\00\80\3f"  ;; (0, 1)
    ;; The hole: its colour at byte 44, set by logo_frame; 4 points.
    "\00\00\00\00" "\04\00\00\00"
    "\00\00\80\3e" "\00\00\80\3e"  ;; (0.25, 0.25)
    "\00\00\40\3f" "\00\00\80\3e"  ;; (0.75, 0.25)
    "\00\00\40\3f" "\00\00\40\3f"  ;; (0.75, 0.75)
    "\00\00\80\3e" "\00\00\40\3f"  ;; (0.25, 0.75)
  )

  (func (export "logo_version") (result i32) (i32.const 1))
  (func (export "logo_length") (result f32) (f32.const 0))

  (func (export "logo_frame") (param $t f32) (param $background i32) (result i32)
    ;; The hole is the background, opaque: 0x00RRGGBB becomes 0xRRGGBBff.
    (i32.store (i32.const 44)
      (i32.or (i32.shl (local.get $background) (i32.const 8)) (i32.const 0xff)))
    ;; The frame is at the start of memory.
    (i32.const 0))
)
"#;

    /// The spec's own example must follow the spec.
    #[test]
    fn the_specs_example_is_a_logo() {
        let bytes = wat::parse_str(SPEC_EXAMPLE).unwrap();
        let mut logo = Logo::load(&bytes).unwrap();
        assert_eq!(logo.length(), 0.);
        let frame = logo.frame(0., 0x1a2b3c).unwrap();
        assert_eq!(frame.polygons.len(), 2);
        assert_eq!(frame.polygons[0].color, 0xff0000ff);
        assert_eq!(frame.polygons[1].color, 0x1a2b3cff);
        assert_eq!(
            frame.polygons[1].points,
            [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]
        );
    }

    #[test]
    fn refuses_imports() {
        let bytes = wat::parse_str(
            r#"(module
                (import "env" "clock" (func))
                (memory (export "memory") 1))"#,
        )
        .unwrap();
        assert!(matches!(Logo::load(&bytes), Err(Error::Imports(what)) if what == "env::clock"));
    }

    #[test]
    fn refuses_too_much_memory() {
        let bytes = logo(9, "f32.const 2", "i32.const 0");
        assert_eq!(
            Logo::load(&bytes).err(),
            Some(Error::MemoryTooBig(9 * 65536))
        );
    }

    #[test]
    fn cant_grow_past_the_limit() {
        // Grows by 8 pages: 9 in all, past the limit, so it gets -1 back;
        // then reads its frame at that address, which is out of bounds.
        let bytes = logo(1, "f32.const 2", "i32.const 8 memory.grow");
        let mut logo = Logo::load(&bytes).unwrap();
        assert!(matches!(logo.frame(0., 0), Err(Error::BadFrame(_))));
        assert!(logo.memory_size() <= MAX_MEMORY);
    }

    #[test]
    fn a_loop_forever_runs_out_of_fuel_and_stays_broken() {
        let bytes = logo(1, "f32.const 2", "(loop br 0) i32.const 0");
        let mut logo = Logo::load(&bytes).unwrap();
        assert_eq!(logo.frame(0., 0).err(), Some(Error::OutOfFuel));
        assert!(logo.is_broken());
        assert_eq!(logo.frame(0., 0).err(), Some(Error::Broken));
    }

    #[test]
    fn refuses_bad_lengths_and_versions() {
        let bytes = logo(1, "f32.const 61", "i32.const 0");
        assert_eq!(Logo::load(&bytes).err(), Some(Error::Length(61.)));
        let bytes = logo(1, "f32.const nan", "i32.const 0");
        assert!(matches!(Logo::load(&bytes), Err(Error::Length(_))));
    }

    #[test]
    fn refuses_frames_outside_memory() {
        // At the very end: not even the count fits.
        let bytes = logo(1, "f32.const 2", "i32.const 65536");
        let mut logo = Logo::load(&bytes).unwrap();
        assert!(matches!(logo.frame(0., 0), Err(Error::BadFrame(_))));
        // Not aligned.
        let bytes = logo_unaligned();
        let mut logo = Logo::load(&bytes).unwrap();
        assert!(matches!(logo.frame(0., 0), Err(Error::BadFrame(_))));
    }

    #[test]
    fn a_trap_breaks_it() {
        let bytes = logo(1, "f32.const 2", "unreachable");
        let mut logo = Logo::load(&bytes).unwrap();
        assert!(matches!(logo.frame(0., 0), Err(Error::Trap(_))));
    }

    #[test]
    fn refuses_what_isnt_a_logo() {
        assert_eq!(
            Logo::load(b"GIF89a").err().map(|e| e.to_string()),
            Some("not a WebAssembly file".into())
        );
        let no_frame = wat::parse_str(
            r#"(module
                (memory (export "memory") 1)
                (func (export "logo_version") (result i32) i32.const 1)
                (func (export "logo_length") (result f32) f32.const 1))"#,
        )
        .unwrap();
        assert!(matches!(
            Logo::load(&no_frame),
            Err(Error::MissingExport("logo_frame", _))
        ));
        assert_eq!(
            Logo::load(&vec![0; MAX_FILE + 1]).err(),
            Some(Error::TooBig(MAX_FILE + 1))
        );
    }
}
