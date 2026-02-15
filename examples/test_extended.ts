// Test at(), splice(), flat(), and other new methods
const arr = [10, 20, 30, 40, 50];

// at() with positive and negative index
console.log(arr.at(0)); // 10
console.log(arr.at(-1)); // 50
console.log(arr.at(-2)); // 40

// String at()
console.log("hello".at(0)); // h
console.log("hello".at(-1)); // o

// splice - delete elements
const items = [1, 2, 3, 4, 5];
const removed = items.splice(1, 2);
console.log(items); // [1, 4, 5]
console.log(removed); // [2, 3]

// flat
const nested = [[1, 2], [3, 4], [5]];
console.log(nested.flat()); // [1, 2, 3, 4, 5]

// Array.isArray
console.log(Array.isArray([1, 2])); // true
console.log(Array.isArray(42)); // false

// charCodeAt
console.log("A".charCodeAt(0)); // 65

// padStart / padEnd
console.log("7".padStart(3, "0")); // 007
console.log("hi".padEnd(5, "!")); // hi!!!

// repeat
console.log("ha".repeat(3)); // hahaha
