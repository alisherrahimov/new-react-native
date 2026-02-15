// Test array methods
const arr: number[] = [1, 2, 3];
arr.push(4);
console.log(arr);

const last = arr.pop();
console.log(last);
console.log(arr);

// Test string length via GetField
const greeting: string = "hello world";
console.log(greeting.length);

// Test indexOf
const idx = arr.indexOf(2);
console.log(idx);

// Test includes
const has = arr.includes(3);
console.log(has);

// Test join
const joined = arr.join(" - ");
console.log(joined);

// Test slice
const sliced = arr.slice(1, 3);
console.log(sliced);
