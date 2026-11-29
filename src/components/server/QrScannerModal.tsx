import React, { useRef } from 'react';
import { View, Text, Modal, TouchableOpacity } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { CameraView } from 'expo-camera';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';

interface Props {
  visible: boolean;
  /** Called once with the first QR code's text. */
  onScanned: (data: string) => void;
  onClose: () => void;
}

/**
 * Full-screen QR scanner for the server's pairing code. The caller asks for the camera
 * permission before opening it — nothing here requests it.
 */
export default function QrScannerModal({ visible, onScanned, onClose }: Props) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  // The camera keeps firing while the same code stays in view.
  const handled = useRef(false);

  return (
    <Modal
      visible={visible}
      animationType="slide"
      onRequestClose={onClose}
      onShow={() => {
        handled.current = false;
      }}
    >
      <SafeAreaView style={styles.container}>
        <View style={styles.header}>
          <Text style={styles.title}>Scan the pairing code</Text>
          <TouchableOpacity onPress={onClose} accessibilityLabel="Close scanner">
            <Ionicons name="close" size={28} color={colors.textPrimary} />
          </TouchableOpacity>
        </View>
        {visible && (
          <CameraView
            style={styles.camera}
            facing="back"
            barcodeScannerSettings={{ barcodeTypes: ['qr'] }}
            onBarcodeScanned={({ data }) => {
              if (handled.current) return;
              handled.current = true;
              onScanned(data);
            }}
          />
        )}
        <Text style={styles.hint}>
          In the server's web UI, open Settings → Devices and point the camera at the pairing
          QR code.
        </Text>
      </SafeAreaView>
    </Modal>
  );
}

const createStyles = (theme: Theme) => ({
  container: { flex: 1, backgroundColor: theme.colors.background },
  header: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.lg,
  },
  title: { ...theme.typography.subtitle },
  camera: { flex: 1 },
  hint: {
    ...theme.typography.caption,
    textAlign: 'center' as const,
    padding: theme.spacing.lg,
  },
});
