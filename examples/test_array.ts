// Test Array find, findIndex, some, every, sort
const nums = [1, 2, 3, 4, 5];

const found = nums.find((n: number) => n > 3);
console.log(found);

const idx = nums.findIndex((n: number) => n > 3);
console.log(idx);

const hasLarge = nums.some((n: number) => n > 4);
console.log(hasLarge);

const allPositive = nums.every((n: number) => n > 0);
console.log(allPositive);

const allLarge = nums.every((n: number) => n > 3);
console.log(allLarge);

const unsorted = [5, 2, 8, 1, 4];
unsorted.sort();
console.log(unsorted);
