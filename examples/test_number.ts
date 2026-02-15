// Test Number and String static builtins
console.log(Number.parseInt("42")); // 42
console.log(Number.parseInt("0xFF")); // 255
console.log(Number.parseInt("3.14abc")); // 3
console.log(Number.parseFloat("3.14")); // 3.14
console.log(Number.isNaN(0 / 0)); // true  (NaN)
console.log(Number.isNaN(42)); // false
console.log(Number.isFinite(42)); // true
console.log(Number.isFinite(1 / 0)); // false (Infinity)
console.log(String.fromCharCode(65)); // A
console.log(String.fromCharCode(72)); // H
