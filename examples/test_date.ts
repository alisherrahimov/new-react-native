// Test Date object (full support)
const d = new Date();
console.log(d.getTime() > 0); // true

const year = d.getFullYear();
console.log(year >= 2024); // true

const month = d.getMonth();
console.log(month >= 0); // true (0-indexed)
console.log(month < 12); // true

const day = d.getDate();
console.log(day >= 1); // true
console.log(day <= 31); // true

const hours = d.getHours();
console.log(hours >= 0); // true
console.log(hours < 24); // true

const minutes = d.getMinutes();
console.log(minutes >= 0); // true
console.log(minutes < 60); // true

const seconds = d.getSeconds();
console.log(seconds >= 0); // true
console.log(seconds < 60); // true

const iso = d.toISOString();
console.log(iso); // e.g. "2026-02-15T18:55:00.000Z"

// Test Date.now() still works
const now = Date.now();
console.log(now > 0); // true

// Test new Date(ms) from timestamp
const d2 = new Date(0);
console.log(d2.getFullYear()); // 1970
console.log(d2.getMonth()); // 0 (January)
console.log(d2.getDate()); // 1
console.log(d2.getHours()); // 0
console.log(d2.getMinutes()); // 0
console.log(d2.getSeconds()); // 0
