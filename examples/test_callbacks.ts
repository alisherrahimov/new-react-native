// Test all callback methods individually
const nums: number[] = [1, 2, 3, 4, 5];

// map
const doubled = nums.map((x: number): number => x * 2);
console.log(doubled);

// filter - use greater than comparison (not modulo which may not lower)
const big = nums.filter((x: number): boolean => x > 3);
console.log(big);

// reduce with initial value
const sum = nums.reduce((acc: number, x: number): number => acc + x, 0);
console.log(sum);

// forEach
console.log("forEach:");
nums.forEach((x: number): void => {
  console.log(x);
});
