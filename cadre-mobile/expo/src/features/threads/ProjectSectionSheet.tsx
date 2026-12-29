import {
  projectSectionEditorParams,
  sectionFromFolder,
  type HomeProjectScope,
} from "@t3tools/client-runtime/state/home-project-scopes";
import {
  toggleProjectSection,
  isSectionNameAvailable,
  saveProjectSection,
  sectionMembership,
  toggleSectionSelection,
} from "@t3tools/client-runtime/state/project-sections";
import { useState } from "react";
import { useNavigation, type StaticScreenProps } from "@react-navigation/native";
import type { ProjectSectionEditorParams } from "@t3tools/client-runtime/state/home-project-scopes";
import { useGT } from "gt-react-native";
import { Pressable, View } from "react-native";
import { AppText, AppTextInput } from "../../components/ui/AppText";
import { SymbolView } from "../../components/ui/AppSymbol";
import { Button } from "../../components/ui/Button";
import { FitSheet } from "../../components/ui/FitSheet";
import { SheetHeader } from "../../components/ui/SheetHeader";
import { useProjectSections } from "./use-thread-list-shelf-preferences";
export type ProjectSectionHeaderProps = {
  readonly folderKey: string;
  readonly scopes: ReadonlyMap<string, HomeProjectScope>;
  readonly collapsed: boolean;
  readonly sidebarPane: boolean;
  readonly onToggle: (key: string) => void;
};
export function ProjectSectionHeader({
  folderKey,
  scopes,
  collapsed,
  sidebarPane,
  onToggle,
}: ProjectSectionHeaderProps) {
  const navigation = useNavigation();
  const { sections, update } = useProjectSections();
  const section = sectionFromFolder(sections, folderKey);
  const toggle = () =>
    section ? update((prev) => toggleProjectSection(prev, section.id)) : onToggle(folderKey);
  const closed = section?.collapsed ?? collapsed;

  const gt = useGT();
  const tint = sidebarPane ? "accent-drawer-foreground-muted" : "accent-foreground-muted";
  return (
    <View
      className={section ? "flex-row items-center ps-4 pe-1" : "mt-2 flex-row items-center px-1"}
    >
      <Pressable
        className="min-h-11 flex-1 flex-row items-center"
        accessibilityRole="button"
        accessibilityState={{ expanded: !closed }}
        onPress={toggle}
      >
        <View className="w-11 items-center">
          <SymbolView
            name={closed ? "chevron.right" : "chevron.down"}
            size={12}
            tintColorClassName={tint}
          />
        </View>
        {section && (
          <View className="pe-2">
            <SymbolView name="square.grid.2x2" size={15} tintColorClassName={tint} />
          </View>
        )}
        <AppText
          className={
            section
              ? sidebarPane
                ? "flex-1 text-sm font-medium text-drawer-foreground"
                : "flex-1 text-sm font-medium text-foreground"
              : sidebarPane
                ? "flex-1 text-sm font-semibold text-drawer-foreground-muted"
                : "flex-1 text-sm font-semibold text-foreground-muted"
          }
          numberOfLines={1}
        >
          {section?.name ?? gt`Projects`}
        </AppText>
      </Pressable>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={section ? gt`Edit project group` : gt`New project group`}
        className="size-11 items-center justify-center"
        onPress={() =>
          navigation.navigate(
            "ProjectSectionEdit",
            projectSectionEditorParams(scopes, section?.id ?? null),
          )
        }
      >
        <SymbolView
          name={section ? "ellipsis" : "folder.badge.plus"}
          size={18}
          tintColorClassName={tint}
        />
      </Pressable>
    </View>
  );
}

export function ProjectSectionSheet({ route }: StaticScreenProps<ProjectSectionEditorParams>) {
  const { id, choices } = route.params;
  const gt = useGT();
  const { sections, update } = useProjectSections();
  const navigation = useNavigation();
  const existing = sections.find((s) => s.id === id);
  const [name, setName] = useState(existing?.name ?? "");
  const [selection, setSelection] = useState(() => new Set(existing?.projects));
  const [deleting, setDeleting] = useState(false);
  const valid = isSectionNameAvailable(sections, id, name);
  const membership = sectionMembership(sections);
  const confirm = () => {
    if (!deleting && !valid) return;
    update((prev) =>
      deleting ? prev.filter((s) => s.id !== id) : saveProjectSection(prev, id, name, selection),
    );
    navigation.goBack();
  };

  return (
    <FitSheet
      avoidsKeyboard
      keyboardShouldPersistTaps="handled"
      keyboardDismissMode="on-drag"
      header={
        <SheetHeader
          title={
            deleting ? gt`Delete group` : existing ? gt`Edit project group` : gt`New project group`
          }
          onCancel={() => (deleting ? setDeleting(false) : navigation.goBack())}
          confirm={{
            label: deleting ? gt`Delete group` : existing ? gt`Save` : gt`Create`,
            disabled: !deleting && !valid,
            onPress: confirm,
          }}
        />
      }
    >
      {deleting ? (
        <AppText>{gt`Projects and chats will be kept.`}</AppText>
      ) : (
        <>
          <AppTextInput
            className="min-h-12 rounded-xl bg-subtle px-4 text-base"
            accessibilityLabel={gt`Group name`}
            placeholder={gt`Group name`}
            maxLength={60}
            value={name}
            onChangeText={setName}
          />
          {name.trim() && !valid ? (
            <AppText className="text-sm text-foreground-muted">{gt`This name is already in use.`}</AppText>
          ) : null}
          {choices.map((choice) => {
            const checked = choice.projects.some((k) => selection.has(k));
            const group = choice.projects.map((k) => membership.get(k)).find(Boolean);
            return (
              <Pressable
                key={choice.key}
                accessibilityRole="checkbox"
                accessibilityState={{ checked }}
                className="min-h-12 flex-row items-center gap-2 px-2"
                onPress={() =>
                  setSelection((prev) => toggleSectionSelection(prev, choice.projects, !checked))
                }
              >
                <AppText className="flex-1 text-base" numberOfLines={1}>
                  {choice.title}
                </AppText>
                {group && group.id !== id ? (
                  <AppText className="max-w-28 text-sm text-foreground-muted" numberOfLines={1}>
                    {group.name}
                  </AppText>
                ) : null}
                <SymbolView
                  name={checked ? "checkmark.circle.fill" : "circle"}
                  size={20}
                  tintColorClassName="accent-foreground-muted"
                />
              </Pressable>
            );
          })}
          {existing ? (
            <Button
              fullWidth
              tone="text"
              label={gt`Delete group`}
              onPress={() => setDeleting(true)}
            />
          ) : null}
        </>
      )}
    </FitSheet>
  );
}
