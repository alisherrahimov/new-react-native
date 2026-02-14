import React, { useState, useCallback } from 'react';
import { View, Text, FlatList, Pressable } from 'react-native';
import { Product, ProductList } from './types';

interface ProductCardProps {
    item: Product;
    onSelect: (id: number) => void;
}

function ProductCard({ item, onSelect }: ProductCardProps): JSX.Element {
    return (
        <Pressable onPress={() => onSelect(item.price)}>
            <View style={{ padding: 12, borderBottomWidth: 1, borderColor: '#eee' }}>
                <Text style={{ fontSize: 16, fontWeight: 'bold' }}>{item.name}</Text>
                <Text style={{ fontSize: 14, color: '#666' }}>${item.price}</Text>
                <Text style={{ fontSize: 12, color: item.inStock ? 'green' : 'red' }}>
                    {item.inStock ? 'In Stock' : 'Out of Stock'}
                </Text>
            </View>
        </Pressable>
    );
}

interface ProductListScreenProps {
    items: ProductList;
}

function ProductListScreen({ items }: ProductListScreenProps): JSX.Element {
    const [selectedTotal, setSelectedTotal] = useState<number>(0);

    const handleSelect = useCallback((price: number) => {
        setSelectedTotal((prev: number) => prev + price);
    }, []);

    const renderItem = ({ item }: { item: Product }) => (
        <ProductCard item={item} onSelect={handleSelect} />
    );

    return (
        <View style={{ flex: 1 }}>
            <Text style={{ fontSize: 20, padding: 16 }}>
                Selected Total: ${selectedTotal}
            </Text>
            <FlatList
                data={items}
                renderItem={renderItem}
                keyExtractor={(item: Product) => item.name}
            />
        </View>
    );
}

export default ProductListScreen;
