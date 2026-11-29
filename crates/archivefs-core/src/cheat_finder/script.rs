//! Finder commands, typed at the `finder>` prompt or read from a script
//! file (Tier B: parsing only, nothing is run here).
//!
//! Every command reads memory or moves the game in time (pause, play,
//! single frames). None writes memory, freezes a value, or saves or loads
//! a state: words that ask for that are refused with a plain explanation.
//!
//! Script files hold one command per line; blank lines and text after `#`
//! are ignored.

use std::fmt;

use archivefs_memscan::{ByteOrder, Value, ValueType};

/// Largest `step`: about 2.5 minutes of a 60 Hz game.
pub const MAX_STEP: u32 = 10_000;
/// Default and largest number of candidates `list` shows.
pub const DEFAULT_LIST: usize = 20;
pub const MAX_LIST: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Start {
    Unknown,
    Exact(Value),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Compare {
    Same,
    Changed,
    Increased,
    Decreased,
    IncreasedBy(Value),
    DecreasedBy(Value),
    Exact(Value),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// Take the first snapshot and start a search.
    Start {
        ty: ValueType,
        start: Start,
    },
    /// Take a snapshot and keep the candidates that moved this way.
    Compare(Compare),
    /// Byte order for multi-byte values where the profile does not know it.
    Order(ByteOrder),
    Play,
    Pause,
    Step(u32),
    List(usize),
    /// Take back the last answer (one only): the places, and the snapshot
    /// the next answer is compared with, are as they were before it.
    Undo,
    Help,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// Not a finder command.
    Unknown(String),
    /// A command that would change the game; the finder only reads.
    ReadOnly(String),
    /// Right command, wrong or missing argument.
    Usage {
        command: &'static str,
        usage: &'static str,
        problem: String,
    },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(word) => write!(
                f,
                "\"{word}\" is not a finder command. Type \"help\" to see the commands."
            ),
            Self::ReadOnly(word) => write!(
                f,
                "\"{word}\" would change the game. The finder only reads memory; it never \
                 writes, freezes, or saves or loads a state."
            ),
            Self::Usage {
                command,
                usage,
                problem,
            } => write!(f, "{command}: {problem}. Use: {usage}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// The help text shown by `help`.
pub const HELP: &str = "\
Commands (the game is paused whenever memory is read):
  start <type> unknown      begin a search when you don't know the value
  start <type> exact <n>    begin a search for places holding n
  same                      keep places that did not change
  changed                   keep places that changed
  increased / decreased     keep places that went up / down
  increased-by <n>          keep places that went up by exactly n
  decreased-by <n>          keep places that went down by exactly n
  exact <n>                 keep places that now hold n
  order little|big          byte order to use where it is not known
  play                      let the game run
  pause                     pause the game
  step <frames>             run this many frames, then pause
  list [count]              show the places still matching
  undo                      take back your last answer (one only)
  help                      show this
  quit                      close the finder
Types: u8 i8 u16 i16 u32 i32 u64 i64 f32 f64 (u = never negative).";

const START_USAGE: &str = "start <type> unknown | start <type> exact <n>";

/// Words people might try that would change the game.
const WRITE_WORDS: [&str; 11] = [
    "write",
    "poke",
    "set",
    "freeze",
    "lock",
    "load",
    "save",
    "load-state",
    "save-state",
    "restore",
    "reset",
];

/// Parses one line. `Ok(None)` for a blank or comment-only line. `ty` is
/// the current search's type, needed to read a number for `exact`,
/// `increased-by` and `decreased-by` (`None` before `start`).
pub fn parse_line(line: &str, ty: Option<ValueType>) -> Result<Option<Command>, ParseError> {
    let line = line.split('#').next().unwrap_or("").trim();
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some((&first, rest)) = words.split_first() else {
        return Ok(None);
    };
    let word = first.to_ascii_lowercase();
    if WRITE_WORDS.contains(&word.as_str()) {
        return Err(ParseError::ReadOnly(first.to_string()));
    }
    let no_args = |command: &'static str, cmd: Command| -> Result<Option<Command>, ParseError> {
        if rest.is_empty() {
            Ok(Some(cmd))
        } else {
            Err(ParseError::Usage {
                command,
                usage: command,
                problem: "this command takes nothing after it".into(),
            })
        }
    };
    let compare_value = |command: &'static str, usage: &'static str| match (rest, ty) {
        (_, None) => Err(ParseError::Usage {
            command,
            usage,
            problem: "start a search first".into(),
        }),
        ([n], Some(ty)) => parse_value(n, ty).map_err(|problem| ParseError::Usage {
            command,
            usage,
            problem,
        }),
        _ => Err(ParseError::Usage {
            command,
            usage,
            problem: "give exactly one number".into(),
        }),
    };
    let cmd = match word.as_str() {
        "start" => return parse_start(rest).map(Some),
        "same" | "unchanged" => return no_args("same", Command::Compare(Compare::Same)),
        "changed" => return no_args("changed", Command::Compare(Compare::Changed)),
        "increased" => return no_args("increased", Command::Compare(Compare::Increased)),
        "decreased" => return no_args("decreased", Command::Compare(Compare::Decreased)),
        "play" | "resume" => return no_args("play", Command::Play),
        "pause" => return no_args("pause", Command::Pause),
        "help" | "?" => return no_args("help", Command::Help),
        "undo" => return no_args("undo", Command::Undo),
        "quit" | "exit" => return no_args("quit", Command::Quit),
        "increased-by" => Command::Compare(Compare::IncreasedBy(compare_value(
            "increased-by",
            "increased-by <n>",
        )?)),
        "decreased-by" => Command::Compare(Compare::DecreasedBy(compare_value(
            "decreased-by",
            "decreased-by <n>",
        )?)),
        "exact" => Command::Compare(Compare::Exact(compare_value("exact", "exact <n>")?)),
        "order" => Command::Order(match rest {
            [o] if o.eq_ignore_ascii_case("little") => ByteOrder::Little,
            [o] if o.eq_ignore_ascii_case("big") => ByteOrder::Big,
            _ => {
                return Err(ParseError::Usage {
                    command: "order",
                    usage: "order little|big",
                    problem: "say little or big".into(),
                });
            }
        }),
        "step" => Command::Step(match rest {
            [] => 1,
            [n] => match n.parse::<u32>() {
                Ok(n) if (1..=MAX_STEP).contains(&n) => n,
                _ => {
                    return Err(ParseError::Usage {
                        command: "step",
                        usage: "step <frames>",
                        problem: format!("frames must be a whole number from 1 to {MAX_STEP}"),
                    });
                }
            },
            _ => {
                return Err(ParseError::Usage {
                    command: "step",
                    usage: "step <frames>",
                    problem: "give one number".into(),
                });
            }
        }),
        "list" => Command::List(match rest {
            [] => DEFAULT_LIST,
            [n] => match n.parse::<usize>() {
                Ok(n) if (1..=MAX_LIST).contains(&n) => n,
                _ => {
                    return Err(ParseError::Usage {
                        command: "list",
                        usage: "list [count]",
                        problem: format!("count must be a whole number from 1 to {MAX_LIST}"),
                    });
                }
            },
            _ => {
                return Err(ParseError::Usage {
                    command: "list",
                    usage: "list [count]",
                    problem: "give at most one number".into(),
                });
            }
        }),
        _ => return Err(ParseError::Unknown(first.to_string())),
    };
    Ok(Some(cmd))
}

fn parse_start(rest: &[&str]) -> Result<Command, ParseError> {
    let usage = |problem: String| ParseError::Usage {
        command: "start",
        usage: START_USAGE,
        problem,
    };
    let (ty_word, mode) = match rest {
        [t, m, ..] => (*t, *m),
        _ => return Err(usage("give a type and unknown or exact <n>".into())),
    };
    let ty = parse_type(ty_word).ok_or_else(|| usage(format!("\"{ty_word}\" is not a type")))?;
    let start = match (mode.to_ascii_lowercase().as_str(), &rest[2..]) {
        ("unknown", []) => Start::Unknown,
        ("exact", [n]) => Start::Exact(parse_value(n, ty).map_err(usage)?),
        _ => {
            return Err(usage(
                "after the type say unknown, or exact and one number".into(),
            ));
        }
    };
    Ok(Command::Start { ty, start })
}

pub fn parse_type(word: &str) -> Option<ValueType> {
    Some(match word.to_ascii_lowercase().as_str() {
        "u8" => ValueType::U8,
        "i8" => ValueType::I8,
        "u16" => ValueType::U16,
        "i16" => ValueType::I16,
        "u32" => ValueType::U32,
        "i32" => ValueType::I32,
        "u64" => ValueType::U64,
        "i64" => ValueType::I64,
        "f32" => ValueType::F32,
        "f64" => ValueType::F64,
        _ => return None,
    })
}

/// A number for `ty`: decimal, or `0x` hex for integers. Refuses anything
/// that does not fit the type, rather than wrapping it.
pub fn parse_value(text: &str, ty: ValueType) -> Result<Value, String> {
    let int = || -> Result<i128, String> {
        let (neg, digits) = match text.strip_prefix('-') {
            Some(d) => (true, d),
            None => (false, text),
        };
        let magnitude = match digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            Some(hex) => i128::from_str_radix(hex, 16),
            None => digits.parse::<i128>(),
        }
        .map_err(|_| format!("\"{text}\" is not a whole number"))?;
        Ok(if neg { -magnitude } else { magnitude })
    };
    let fit = |what: &str| format!("{text} does not fit in {what}");
    Ok(match ty {
        ValueType::U8 => Value::U8(u8::try_from(int()?).map_err(|_| fit("u8 (0 to 255)"))?),
        ValueType::I8 => Value::I8(i8::try_from(int()?).map_err(|_| fit("i8 (-128 to 127)"))?),
        ValueType::U16 => Value::U16(u16::try_from(int()?).map_err(|_| fit("u16 (0 to 65535)"))?),
        ValueType::I16 => Value::I16(i16::try_from(int()?).map_err(|_| fit("i16"))?),
        ValueType::U32 => Value::U32(u32::try_from(int()?).map_err(|_| fit("u32"))?),
        ValueType::I32 => Value::I32(i32::try_from(int()?).map_err(|_| fit("i32"))?),
        ValueType::U64 => Value::U64(u64::try_from(int()?).map_err(|_| fit("u64"))?),
        ValueType::I64 => Value::I64(i64::try_from(int()?).map_err(|_| fit("i64"))?),
        ValueType::F32 => Value::F32(parse_float(text)? as f32),
        ValueType::F64 => Value::F64(parse_float(text)?),
    })
}

fn parse_float(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(v),
        _ => Err(format!("\"{text}\" is not a finite number")),
    }
}

/// Parses a whole script. Type-dependent numbers are read with the type of
/// the most recent `start`. Stops at the first bad line, giving its number.
pub fn parse_script(text: &str) -> Result<Vec<(usize, Command)>, (usize, ParseError)> {
    let mut out = Vec::new();
    let mut ty = None;
    for (i, line) in text.lines().enumerate() {
        match parse_line(line, ty) {
            Ok(Some(cmd)) => {
                if let Command::Start { ty: t, .. } = cmd {
                    ty = Some(t);
                }
                out.push((i + 1, cmd));
            }
            Ok(None) => {}
            Err(e) => return Err((i + 1, e)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(line: &str, ty: Option<ValueType>) -> Command {
        parse_line(line, ty).unwrap().unwrap()
    }

    #[test]
    fn every_command_parses() {
        let u8t = Some(ValueType::U8);
        assert_eq!(
            one("start u16 unknown", None),
            Command::Start {
                ty: ValueType::U16,
                start: Start::Unknown
            }
        );
        assert_eq!(
            one("START U8 exact 0x10", None),
            Command::Start {
                ty: ValueType::U8,
                start: Start::Exact(Value::U8(16))
            }
        );
        assert_eq!(one("same", u8t), Command::Compare(Compare::Same));
        assert_eq!(one("unchanged", u8t), Command::Compare(Compare::Same));
        assert_eq!(one("changed", u8t), Command::Compare(Compare::Changed));
        assert_eq!(one("increased", u8t), Command::Compare(Compare::Increased));
        assert_eq!(one("decreased", u8t), Command::Compare(Compare::Decreased));
        assert_eq!(
            one("increased-by 1", u8t),
            Command::Compare(Compare::IncreasedBy(Value::U8(1)))
        );
        assert_eq!(
            one("decreased-by 2", u8t),
            Command::Compare(Compare::DecreasedBy(Value::U8(2)))
        );
        assert_eq!(
            one("exact 3", u8t),
            Command::Compare(Compare::Exact(Value::U8(3)))
        );
        assert_eq!(one("order big", None), Command::Order(ByteOrder::Big));
        assert_eq!(one("play", None), Command::Play);
        assert_eq!(one("pause", None), Command::Pause);
        assert_eq!(one("step", None), Command::Step(1));
        assert_eq!(one("step 4", None), Command::Step(4));
        assert_eq!(one("list", None), Command::List(DEFAULT_LIST));
        assert_eq!(one("list 5", None), Command::List(5));
        assert_eq!(one("help", None), Command::Help);
        assert_eq!(one("undo", None), Command::Undo);
        assert_eq!(one("quit", None), Command::Quit);
        assert_eq!(parse_line("   # only a comment", None), Ok(None));
        assert_eq!(parse_line("", None), Ok(None));
        assert_eq!(one("step 3 # trailing note", None), Command::Step(3));
    }

    #[test]
    fn words_that_would_change_the_game_are_refused() {
        for word in WRITE_WORDS {
            let line = format!("{word} 0x5c78 3");
            match parse_line(&line, Some(ValueType::U8)) {
                Err(ParseError::ReadOnly(w)) => assert_eq!(w, word),
                other => panic!("{word}: {other:?}"),
            }
        }
        let text = parse_line("POKE 1 2", None).unwrap_err().to_string();
        assert!(text.contains("only reads memory"), "{text}");
    }

    #[test]
    fn numbers_must_fit_the_type() {
        assert_eq!(parse_value("255", ValueType::U8), Ok(Value::U8(255)));
        assert!(parse_value("256", ValueType::U8).is_err());
        assert!(parse_value("-1", ValueType::U8).is_err());
        assert_eq!(parse_value("-128", ValueType::I8), Ok(Value::I8(-128)));
        assert!(parse_value("-129", ValueType::I8).is_err());
        assert_eq!(
            parse_value("0xFFFF", ValueType::U16),
            Ok(Value::U16(0xFFFF))
        );
        assert!(parse_value("0x10000", ValueType::U16).is_err());
        assert_eq!(parse_value("1.5", ValueType::F32), Ok(Value::F32(1.5)));
        assert!(parse_value("nan", ValueType::F64).is_err());
        assert!(parse_value("inf", ValueType::F64).is_err());
        assert!(parse_value("three", ValueType::U8).is_err());
    }

    #[test]
    fn bad_lines_explain_themselves() {
        let e = parse_line("exact 3", None).unwrap_err().to_string();
        assert!(e.contains("start a search first"), "{e}");
        let e = parse_line("start u8", None).unwrap_err().to_string();
        assert!(e.contains("Use: start <type>"), "{e}");
        let e = parse_line("start u12 unknown", None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a type"), "{e}");
        let e = parse_line("step 0", None).unwrap_err().to_string();
        assert!(e.contains("from 1 to"), "{e}");
        let e = parse_line("step 10001", None).unwrap_err().to_string();
        assert!(e.contains("from 1 to"), "{e}");
        let e = parse_line("same please", None).unwrap_err().to_string();
        assert!(e.contains("takes nothing"), "{e}");
        let e = parse_line("dance", None).unwrap_err().to_string();
        assert!(e.contains("not a finder command"), "{e}");
    }

    #[test]
    fn a_script_uses_the_type_of_its_latest_start() {
        let script = "\
# Gate 4a
start u16 unknown
step 1
increased-by 1
start u8 exact 7
decreased-by 1
";
        let cmds = parse_script(script).unwrap();
        assert_eq!(cmds.len(), 5);
        assert_eq!(cmds[0].0, 2, "line numbers are kept");
        assert_eq!(
            cmds[2].1,
            Command::Compare(Compare::IncreasedBy(Value::U16(1)))
        );
        assert_eq!(
            cmds[4].1,
            Command::Compare(Compare::DecreasedBy(Value::U8(1)))
        );
        let err = parse_script("start u8 unknown\nexact 300\n").unwrap_err();
        assert_eq!(err.0, 2);
    }
}
