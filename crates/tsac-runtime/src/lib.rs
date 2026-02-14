//! tsac-runtime: Value system and built-in operations for the TS-Aware VM.
//!
//! Provides:
//! - `Value` enum representing all JS runtime values
//! - Arithmetic, comparison, and string operations
//! - Built-in function dispatch (console.log, Math.*, Array.*)

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

// ═══════════════════════════════════════════════════════════════════════════
// Runtime Values
// ═══════════════════════════════════════════════════════════════════════════

/// A runtime value in the TS-Aware VM.
#[derive(Clone, Debug)]
pub enum Value {
    /// IEEE 754 double (JS `number`)
    Number(f64),
    /// Boolean
    Bool(bool),
    /// Heap-allocated string (Rc for cheap cloning)
    Str(Rc<String>),
    /// Null
    Null,
    /// Undefined
    Undefined,
    /// Heap-allocated object (field map)
    Object(Rc<RefCell<HashMap<String, Value>>>),
    /// Heap-allocated array
    Array(Rc<RefCell<Vec<Value>>>),
    /// Function reference (index into function table)
    Function(u32),
    /// Closure: function + captured environment
    Closure { func_idx: u32, captures: Vec<Value> },
    /// Class instance: class name + instance fields
    ClassInstance {
        class_name: Rc<String>,
        fields: Rc<RefCell<HashMap<String, Value>>>,
    },
}

impl Value {
    /// Create a string value
    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(Rc::new(s.into()))
    }

    /// Create an empty object
    pub fn object() -> Value {
        Value::Object(Rc::new(RefCell::new(HashMap::new())))
    }

    /// Create an empty array
    pub fn array() -> Value {
        Value::Array(Rc::new(RefCell::new(Vec::new())))
    }

    /// Create an array with elements
    pub fn array_from(elems: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(elems)))
    }

    /// Create a closure value
    pub fn closure(func_idx: u32, captures: Vec<Value>) -> Value {
        Value::Closure { func_idx, captures }
    }

    /// Create a class instance
    pub fn class_instance(name: impl Into<String>) -> Value {
        Value::ClassInstance {
            class_name: Rc::new(name.into()),
            fields: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    // -----------------------------------------------------------------------
    // Type checks
    // -----------------------------------------------------------------------

    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::Bool(b) => *b,
            Value::Str(s) => !s.is_empty(),
            Value::Null | Value::Undefined => false,
            Value::Object(_) | Value::Array(_) | Value::Function(_) => true,
            Value::Closure { .. } | Value::ClassInstance { .. } => true,
        }
    }

    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Number(_) => "number",
            Value::Bool(_) => "boolean",
            Value::Str(_) => "string",
            Value::Null => "object", // JS quirk
            Value::Undefined => "undefined",
            Value::Object(_) => "object",
            Value::Array(_) => "object",
            Value::Function(_) => "function",
            Value::Closure { .. } => "function",
            Value::ClassInstance { .. } => "object",
        }
    }

    pub fn as_number(&self) -> f64 {
        match self {
            Value::Number(n) => *n,
            Value::Bool(true) => 1.0,
            Value::Bool(false) => 0.0,
            Value::Str(s) => s.parse::<f64>().unwrap_or(f64::NAN),
            Value::Null => 0.0,
            Value::Undefined => f64::NAN,
            _ => f64::NAN,
        }
    }

    pub fn as_bool(&self) -> bool {
        self.is_truthy()
    }

    // -----------------------------------------------------------------------
    // Arithmetic
    // -----------------------------------------------------------------------

    pub fn add(&self, rhs: &Value) -> Value {
        // String concatenation takes priority (like JS)
        match (self, rhs) {
            (Value::Str(_), _) | (_, Value::Str(_)) => Value::str(format!("{}{}", self, rhs)),
            _ => Value::Number(self.as_number() + rhs.as_number()),
        }
    }

    pub fn sub(&self, rhs: &Value) -> Value {
        Value::Number(self.as_number() - rhs.as_number())
    }

    pub fn mul(&self, rhs: &Value) -> Value {
        Value::Number(self.as_number() * rhs.as_number())
    }

    pub fn div(&self, rhs: &Value) -> Value {
        Value::Number(self.as_number() / rhs.as_number())
    }

    pub fn rem(&self, rhs: &Value) -> Value {
        Value::Number(self.as_number() % rhs.as_number())
    }

    pub fn neg(&self) -> Value {
        Value::Number(-self.as_number())
    }

    // -----------------------------------------------------------------------
    // Comparison
    // -----------------------------------------------------------------------

    pub fn strict_eq(&self, rhs: &Value) -> Value {
        Value::Bool(match (self, rhs) {
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Null, Value::Null) => true,
            (Value::Undefined, Value::Undefined) => true,
            _ => false,
        })
    }

    pub fn strict_neq(&self, rhs: &Value) -> Value {
        match self.strict_eq(rhs) {
            Value::Bool(b) => Value::Bool(!b),
            _ => Value::Bool(true),
        }
    }

    pub fn lt(&self, rhs: &Value) -> Value {
        Value::Bool(self.as_number() < rhs.as_number())
    }

    pub fn lte(&self, rhs: &Value) -> Value {
        Value::Bool(self.as_number() <= rhs.as_number())
    }

    pub fn gt(&self, rhs: &Value) -> Value {
        Value::Bool(self.as_number() > rhs.as_number())
    }

    pub fn gte(&self, rhs: &Value) -> Value {
        Value::Bool(self.as_number() >= rhs.as_number())
    }

    pub fn not(&self) -> Value {
        Value::Bool(!self.is_truthy())
    }

    // -----------------------------------------------------------------------
    // String operations
    // -----------------------------------------------------------------------

    pub fn str_concat(&self, rhs: &Value) -> Value {
        Value::str(format!("{}{}", self, rhs))
    }

    // -----------------------------------------------------------------------
    // Object operations
    // -----------------------------------------------------------------------

    pub fn get_field(&self, field: &str) -> Value {
        match self {
            Value::Object(map) => map.borrow().get(field).cloned().unwrap_or(Value::Undefined),
            Value::Array(arr) => match field {
                "length" => Value::Number(arr.borrow().len() as f64),
                _ => {
                    if let Ok(idx) = field.parse::<usize>() {
                        arr.borrow().get(idx).cloned().unwrap_or(Value::Undefined)
                    } else {
                        Value::Undefined
                    }
                }
            },
            Value::Str(s) => match field {
                "length" => Value::Number(s.len() as f64),
                _ => Value::Undefined,
            },
            Value::ClassInstance { fields, .. } => fields
                .borrow()
                .get(field)
                .cloned()
                .unwrap_or(Value::Undefined),
            _ => Value::Undefined,
        }
    }

    pub fn set_field(&self, field: &str, value: Value) {
        match self {
            Value::Object(map) => {
                map.borrow_mut().insert(field.to_string(), value);
            }
            Value::ClassInstance { fields, .. } => {
                fields.borrow_mut().insert(field.to_string(), value);
            }
            _ => {}
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Number(n) => {
                if *n == (*n as i64) as f64 && n.is_finite() {
                    write!(f, "{}", *n as i64)
                } else {
                    write!(f, "{}", n)
                }
            }
            Value::Bool(b) => write!(f, "{}", b),
            Value::Str(s) => write!(f, "{}", s),
            Value::Null => write!(f, "null"),
            Value::Undefined => write!(f, "undefined"),
            Value::Object(map) => {
                let m = map.borrow();
                let pairs: Vec<String> = m.iter().map(|(k, v)| format!("{}: {}", k, v)).collect();
                write!(f, "{{ {} }}", pairs.join(", "))
            }
            Value::Array(arr) => {
                let a = arr.borrow();
                let elems: Vec<String> = a.iter().map(|v| format!("{}", v)).collect();
                write!(f, "[{}]", elems.join(", "))
            }
            Value::Function(idx) => write!(f, "[Function #{}]", idx),
            Value::Closure { func_idx, captures } => {
                write!(f, "[Closure #{}, {} captures]", func_idx, captures.len())
            }
            Value::ClassInstance { class_name, fields } => {
                let m = fields.borrow();
                let pairs: Vec<String> = m.iter().map(|(k, v)| format!("{}: {}", k, v)).collect();
                write!(f, "{} {{ {} }}", class_name, pairs.join(", "))
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Built-in Functions
// ═══════════════════════════════════════════════════════════════════════════

/// Output captured by built-in functions (for testing).
#[derive(Debug, Default)]
pub struct Output {
    pub lines: Vec<String>,
}

impl Output {
    pub fn new() -> Self {
        Output { lines: Vec::new() }
    }
}

/// Dispatch a built-in function call by name.
pub fn call_builtin(name: &str, args: &[Value], output: &mut Output) -> Value {
    match name {
        "console.log" => {
            let text: Vec<String> = args.iter().map(|a| format!("{}", a)).collect();
            let line = text.join(" ");
            output.lines.push(line.clone());
            println!("{}", line);
            Value::Undefined
        }
        "Math.floor" => {
            let n = args.first().map(|v| v.as_number()).unwrap_or(f64::NAN);
            Value::Number(n.floor())
        }
        "Math.ceil" => {
            let n = args.first().map(|v| v.as_number()).unwrap_or(f64::NAN);
            Value::Number(n.ceil())
        }
        "Math.round" => {
            let n = args.first().map(|v| v.as_number()).unwrap_or(f64::NAN);
            Value::Number(n.round())
        }
        "Math.abs" => {
            let n = args.first().map(|v| v.as_number()).unwrap_or(f64::NAN);
            Value::Number(n.abs())
        }
        "Math.max" => {
            let result = args
                .iter()
                .map(|v| v.as_number())
                .fold(f64::NEG_INFINITY, f64::max);
            Value::Number(result)
        }
        "Math.min" => {
            let result = args
                .iter()
                .map(|v| v.as_number())
                .fold(f64::INFINITY, f64::min);
            Value::Number(result)
        }
        "Math.sqrt" => {
            let n = args.first().map(|v| v.as_number()).unwrap_or(f64::NAN);
            Value::Number(n.sqrt())
        }
        "Math.random" => {
            // Deterministic for testing — in production would use rand
            Value::Number(0.5)
        }
        "parseInt" => {
            let s = args.first().map(|v| format!("{}", v)).unwrap_or_default();
            let n = s.parse::<i64>().unwrap_or(0) as f64;
            Value::Number(n)
        }
        "parseFloat" => {
            let s = args.first().map(|v| format!("{}", v)).unwrap_or_default();
            let n = s.parse::<f64>().unwrap_or(f64::NAN);
            Value::Number(n)
        }
        "isNaN" => {
            let n = args.first().map(|v| v.as_number()).unwrap_or(f64::NAN);
            Value::Bool(n.is_nan())
        }
        // ── React ──────────────────────────────────────────────────────
        "React.createElement" => {
            // createElement(type, props, ...children)
            // Returns a VNode object: { type, props, children }
            let tag = args.first().cloned().unwrap_or(Value::Null);
            let props = args.get(1).cloned().unwrap_or(Value::Null);

            // Remaining args are children
            let children: Vec<Value> = args.iter().skip(2).cloned().collect();
            let children_val = Value::Array(Rc::new(RefCell::new(children)));

            // Build the VNode object
            let mut fields = std::collections::HashMap::new();
            fields.insert("type".to_string(), tag);
            fields.insert("props".to_string(), props);
            fields.insert("children".to_string(), children_val);
            Value::Object(Rc::new(RefCell::new(fields)))
        }
        _ => Value::Undefined,
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_arithmetic() {
        let a = Value::Number(10.0);
        let b = Value::Number(3.0);

        assert!(matches!(a.add(&b), Value::Number(n) if n == 13.0));
        assert!(matches!(a.sub(&b), Value::Number(n) if n == 7.0));
        assert!(matches!(a.mul(&b), Value::Number(n) if n == 30.0));
        assert!(matches!(a.neg(), Value::Number(n) if n == -10.0));
    }

    #[test]
    fn test_string_concat() {
        let a = Value::str("hello");
        let b = Value::str(" world");
        let result = a.str_concat(&b);
        assert!(matches!(&result, Value::Str(s) if s.as_str() == "hello world"));
    }

    #[test]
    fn test_string_number_add() {
        // JS: "count: " + 5 => "count: 5"
        let a = Value::str("count: ");
        let b = Value::Number(5.0);
        let result = a.add(&b);
        assert!(matches!(&result, Value::Str(s) if s.as_str() == "count: 5"));
    }

    #[test]
    fn test_comparison() {
        let a = Value::Number(5.0);
        let b = Value::Number(3.0);

        assert!(matches!(a.gt(&b), Value::Bool(true)));
        assert!(matches!(a.lt(&b), Value::Bool(false)));
        assert!(matches!(
            a.strict_eq(&Value::Number(5.0)),
            Value::Bool(true)
        ));
        assert!(matches!(a.strict_neq(&b), Value::Bool(true)));
    }

    #[test]
    fn test_truthiness() {
        assert!(Value::Number(1.0).is_truthy());
        assert!(!Value::Number(0.0).is_truthy());
        assert!(Value::str("hello").is_truthy());
        assert!(!Value::str("").is_truthy());
        assert!(Value::Bool(true).is_truthy());
        assert!(!Value::Bool(false).is_truthy());
        assert!(!Value::Null.is_truthy());
        assert!(!Value::Undefined.is_truthy());
    }

    #[test]
    fn test_object_fields() {
        let obj = Value::object();
        obj.set_field("name", Value::str("Alice"));
        obj.set_field("age", Value::Number(30.0));

        assert!(matches!(obj.get_field("name"), Value::Str(s) if s.as_str() == "Alice"));
        assert!(matches!(obj.get_field("age"), Value::Number(n) if n == 30.0));
        assert!(matches!(obj.get_field("missing"), Value::Undefined));
    }

    #[test]
    fn test_array_length() {
        let arr = Value::array_from(vec![
            Value::Number(1.0),
            Value::Number(2.0),
            Value::Number(3.0),
        ]);
        assert!(matches!(arr.get_field("length"), Value::Number(n) if n == 3.0));
        assert!(matches!(arr.get_field("0"), Value::Number(n) if n == 1.0));
    }

    #[test]
    fn test_typeof() {
        assert_eq!(Value::Number(42.0).type_of(), "number");
        assert_eq!(Value::str("hi").type_of(), "string");
        assert_eq!(Value::Bool(true).type_of(), "boolean");
        assert_eq!(Value::Null.type_of(), "object");
        assert_eq!(Value::Undefined.type_of(), "undefined");
        assert_eq!(Value::Function(0).type_of(), "function");
    }

    #[test]
    fn test_builtins() {
        let mut output = Output::new();

        // console.log
        call_builtin(
            "console.log",
            &[Value::str("hello"), Value::Number(42.0)],
            &mut output,
        );
        assert_eq!(output.lines.last().unwrap(), "hello 42");

        // Math.floor
        let r = call_builtin("Math.floor", &[Value::Number(3.7)], &mut output);
        assert!(matches!(r, Value::Number(n) if n == 3.0));

        // Math.max
        let r = call_builtin(
            "Math.max",
            &[Value::Number(1.0), Value::Number(5.0), Value::Number(3.0)],
            &mut output,
        );
        assert!(matches!(r, Value::Number(n) if n == 5.0));
    }

    #[test]
    fn test_display() {
        assert_eq!(format!("{}", Value::Number(42.0)), "42");
        assert_eq!(format!("{}", Value::Number(3.14)), "3.14");
        assert_eq!(format!("{}", Value::str("hello")), "hello");
        assert_eq!(format!("{}", Value::Bool(true)), "true");
        assert_eq!(format!("{}", Value::Null), "null");
    }

    #[test]
    fn test_closure_value() {
        let closure = Value::closure(1, vec![Value::Number(10.0), Value::str("captured")]);
        assert!(closure.is_truthy());
        assert_eq!(closure.type_of(), "function");
        assert_eq!(format!("{}", closure), "[Closure #1, 2 captures]");

        if let Value::Closure { func_idx, captures } = &closure {
            assert_eq!(*func_idx, 1);
            assert_eq!(captures.len(), 2);
        } else {
            panic!("Expected Closure");
        }
    }

    #[test]
    fn test_class_instance() {
        let instance = Value::class_instance("Counter");
        instance.set_field("count", Value::Number(0.0));
        instance.set_field("name", Value::str("my-counter"));

        assert!(matches!(instance.get_field("count"), Value::Number(n) if n == 0.0));
        assert!(matches!(instance.get_field("name"), Value::Str(s) if s.as_str() == "my-counter"));
        assert!(matches!(instance.get_field("missing"), Value::Undefined));

        assert!(instance.is_truthy());
        assert_eq!(instance.type_of(), "object");

        // Set existing field
        instance.set_field("count", Value::Number(1.0));
        assert!(matches!(instance.get_field("count"), Value::Number(n) if n == 1.0));
    }
}
