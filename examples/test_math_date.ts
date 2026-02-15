// Test Math builtins
console.log(Math.abs(-42)); // 42
console.log(Math.abs(3.14)); // 3.14
console.log(Math.sqrt(144)); // 12
console.log(Math.sqrt(2)); // 1.4142...
console.log(Math.trunc(3.7)); // 3
console.log(Math.trunc(-2.9)); // -2
console.log(Math.floor(3.7)); // 3
console.log(Math.ceil(2.1)); // 3
console.log(Math.round(2.5)); // 3
console.log(Math.min(5, 3)); // 3
console.log(Math.max(5, 3)); // 5

// Date.now()
const t = Date.now();
console.log(t > 0); // true
