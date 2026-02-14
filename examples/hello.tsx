const x: number = 5;
const y: string = "hello";
const flag: boolean = true;

interface Product {
  name: string;
  price: number;
  inStock: boolean;
}

function greet(name: string): string {
  return `Hello, ${name}!`;
}

const items: Product[] = [
  { name: "Phone", price: 999, inStock: true },
  { name: "Laptop", price: 1499, inStock: false },
];

function totalPrice(products: Product[]): number {
  return products.reduce((sum, p) => sum + p.price, 0);
}
