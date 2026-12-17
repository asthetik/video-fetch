import { useCallback, useEffect, useRef, useState } from "react";
import {
  BILIBILI_SELECTION_LIMIT_MESSAGE,
  toggleBilibiliSelection,
  toggleVisibleBilibiliSelection,
  type BilibiliSelectable,
} from "../lib/bilibiliSelection";

/**
 * Shared Bilibili batch selection state with the 500-item cap, used by the
 * Space list and the favorites/Watch Later views so every entry point stops
 * at the same backend limit.
 */
export function useBilibiliSelection<T extends BilibiliSelectable>(
  items: readonly T[],
) {
  const [selected, setSelected] = useState<Map<string, T>>(new Map());
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const [selectionNotice, setSelectionNotice] = useState<string | null>(null);
  const selectAllRef = useRef<HTMLInputElement>(null);

  const updateSelected = useCallback(
    (next: Map<string, T>, limited: boolean) => {
      selectedRef.current = next;
      setSelected(next);
      setSelectionNotice(limited ? BILIBILI_SELECTION_LIMIT_MESSAGE : null);
    },
    [],
  );

  const toggleSelect = useCallback(
    (item: T) => {
      const result = toggleBilibiliSelection(selectedRef.current, item);
      updateSelected(result.selected, result.limited);
    },
    [updateSelected],
  );

  const toggleSelectVisible = useCallback(() => {
    const result = toggleVisibleBilibiliSelection(selectedRef.current, items);
    updateSelected(result.selected, result.limited);
  }, [items, updateSelected]);

  const clearSelection = useCallback(() => {
    updateSelected(new Map(), false);
  }, [updateSelected]);

  const allVisibleSelected =
    items.length > 0 && items.every((item) => selected.has(item.bvid));

  useEffect(() => {
    if (selectAllRef.current) {
      selectAllRef.current.indeterminate =
        selected.size > 0 && !allVisibleSelected;
    }
  }, [selected, allVisibleSelected]);

  return {
    selected,
    selectedRef,
    selectionNotice,
    selectAllRef,
    allVisibleSelected,
    updateSelected,
    toggleSelect,
    toggleSelectVisible,
    clearSelection,
  };
}
