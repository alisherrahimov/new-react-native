// Test includes, reverse, toString
const arr = [1, 2, 3, 4, 5];
console.log(arr.includes(3)); // true
console.log(arr.includes(99)); // false

const str = "hello world";
console.log(str.includes("world")); // true
console.log(str.includes("xyz")); // false

const nums = [3, 1, 2];
nums.reverse();
console.log(nums); // [2, 1, 3]

console.log(arr.toString()); // should print something

console.log(arr.indexOf(3)); // 2
console.log(str.indexOf("world")); // 6
