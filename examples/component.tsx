import React from 'react';
import { View, Text, Pressable, StyleSheet } from 'react-native';

interface Props {
    title: string;
    count: number;
    onPress: () => void;
}

function MyComponent(props: Props): JSX.Element {
    const { title, count, onPress } = props;

    return (
        <View style={styles.container}>
            <Text style={styles.title}>{title}</Text>
            <Text style={styles.count}>{count}</Text>
            <Pressable onPress={onPress} style={styles.button}>
                <Text style={styles.buttonText}>Press me</Text>
            </Pressable>
        </View>
    );
}

const styles = StyleSheet.create({
    container: { flex: 1, padding: 16, backgroundColor: '#fff' },
    title: { fontSize: 24, fontWeight: 'bold' },
    count: { fontSize: 18, color: '#666' },
    button: { padding: 12, backgroundColor: '#007AFF', borderRadius: 8 },
    buttonText: { color: '#fff', textAlign: 'center' },
});

export default MyComponent;
