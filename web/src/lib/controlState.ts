let activeAgent: string | null = null;

export const getActiveControlAgent = (): string | null => activeAgent;

export const setActiveControlAgent = (label: string | null): void => {
  activeAgent = label;
};
