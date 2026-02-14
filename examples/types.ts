export interface Product {
  name: string;
  price: number;
  inStock: boolean;
}

export type ProductList = Product[];

export interface CartItem {
  product: Product;
  quantity: number;
}

export type CartTotal = {
  subtotal: number;
  tax: number;
  total: number;
};

export function calculateTotal(items: CartItem[]): CartTotal {
  const subtotal = items.reduce(
    (sum, item) => sum + item.product.price * item.quantity,
    0,
  );
  const tax = subtotal * 0.08;
  return { subtotal, tax, total: subtotal + tax };
}
