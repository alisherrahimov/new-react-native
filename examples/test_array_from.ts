// Test Array.from and console.error/warn
const chars = Array.from("hello");
console.log(chars); // [h, e, l, l, o]

const original = [1, 2, 3];
const copy = Array.from(original);
console.log(copy); // [1, 2, 3]

// console.error/warn should work like console.log
console.error("error message"); // error message
console.warn("warning message"); // warning message

// concat
const a = [1, 2];
const b = [3, 4];
console.log(a.concat(b)); // [1, 2, 3, 4]
