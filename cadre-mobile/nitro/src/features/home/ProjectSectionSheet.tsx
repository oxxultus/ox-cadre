import {
  projectSectionEditorParams,
  sectionFromFolder,
  updateProjectSections,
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
import { useAtomValue } from "@effect/atom-react";
import type { ProjectSections } from "@t3tools/client-runtime/state/project-sections";
import { msg } from "gt-i18n";
import { useNavigation, type StackNavigationProp, useRoute } from "nitro-ui-navigation";
import { Text, TextInput, View } from "nitro-ui-renderer";
import { useMessages } from "../../i18n/messages.ts";
import type { DetailRoutes } from "../../routes.ts";
import { preferencesAtom, readPreferences, savePreferences } from "../../state/preferences.ts";
import { Button } from "../../ui/Button.tsx";
import { Pressable } from "../../ui/Pressable.tsx";
import { Icon } from "../../ui/Icon.tsx";
import { ScrollPage } from "../../ui/ScrollPage.tsx";
import { useTheme } from "../../ui/theme.ts";
function useProjectSections() {
  const { projectSections: sections } = useAtomValue(preferencesAtom);
  function update(change: (sections: ProjectSections) => ProjectSections) {
    void savePreferences(updateProjectSections(readPreferences(), change));
  }
  return { sections, update };
}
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
  const navigation = useNavigation<StackNavigationProp<DetailRoutes>>();
  const { sections, update } = useProjectSections();
  const section = sectionFromFolder(sections, folderKey);
  const toggle = () =>
    section ? update((prev) => toggleProjectSection(prev, section.id)) : onToggle(folderKey);
  const closed = section?.collapsed ?? collapsed;

  const m = useMessages();
  const theme = useTheme();
  const color = sidebarPane ? theme.drawerForegroundMuted : theme.muted;
  return (
    <View
      layout={{
        marginTop: section ? 0 : 8,
        flexDirection: "row",
        alignItems: "center",
        paddingLeft: section ? 32 : 20,
        paddingRight: 10,
      }}
    >
      <Pressable
        layout={{ minHeight: 44, flex: 1, flexDirection: "row", alignItems: "center", gap: 8 }}
        onPress={toggle}
      >
        <Icon name={closed ? "chevron.right" : "chevron.down"} size={12} color={color} />
        {section && <Icon name="square.grid.2x2" size={15} color={color} />}
        <Text
          fontSize={14}
          fontWeight={section ? "medium" : "bold"}
          layout={{ flex: 1 }}
          color={section ? (sidebarPane ? theme.drawerForeground : theme.foreground) : color}
          numberOfLines={1}
        >
          {section?.name ?? m(msg("Projects"))}
        </Text>
      </Pressable>
      <Pressable
        layout={{ height: 44, width: 44, alignItems: "center", justifyContent: "center" }}
        onPress={() =>
          navigation.push(
            "ProjectSectionEdit",
            projectSectionEditorParams(scopes, section?.id ?? null),
          )
        }
      >
        <Icon name={section ? "ellipsis" : "folder.badge.plus"} size={18} color={color} />
      </Pressable>
    </View>
  );
}
export function ProjectSectionSheet() {
  const { id, choices } = useRoute().params as DetailRoutes["ProjectSectionEdit"];
  const theme = useTheme();
  const m = useMessages();
  const { sections, update } = useProjectSections();
  const navigation = useNavigation<StackNavigationProp<DetailRoutes>>();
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
    <ScrollPage lazy gap={12} paddingHorizontal={20} paddingTop={16} paddingBottom={32}>
      {deleting ? (
        <Text fontSize={16} color={theme.foreground}>
          {m(msg("Projects and chats will be kept."))}
        </Text>
      ) : (
        <>
          <Text fontSize={17} color={theme.foreground}>
            {existing ? m(msg("Edit project group")) : m(msg("New project group"))}
          </Text>
          <View
            layout={{ paddingHorizontal: 12 }}
            style={{ background: theme.inputBackground, cornerRadius: 12 }}
          >
            <TextInput
              layout={{ height: 48 }}
              placeholder={m(msg("Group name"))}
              defaultValue={name}
              onTextChanged={({ text }) => setName(text.slice(0, 60))}
            />
          </View>
          {name.trim() && !valid ? (
            <Text fontSize={14} color={theme.muted}>
              {m(msg("This name is already in use."))}
            </Text>
          ) : null}
          {choices.map((choice) => {
            const checked = choice.projects.some((k) => selection.has(k));
            const group = choice.projects.map((k) => membership.get(k)).find(Boolean);
            return (
              <Pressable
                key={choice.key}
                layout={{ minHeight: 44, flexDirection: "row", alignItems: "center", gap: 8 }}
                onPress={() =>
                  setSelection((prev) => toggleSectionSelection(prev, choice.projects, !checked))
                }
              >
                <Text fontSize={16} color={theme.foreground} layout={{ flex: 1 }} numberOfLines={1}>
                  {choice.title}
                </Text>
                {group && group.id !== id ? (
                  <Text
                    fontSize={13}
                    color={theme.muted}
                    layout={{ maxWidth: 110 }}
                    numberOfLines={1}
                  >
                    {group.name}
                  </Text>
                ) : null}
                <Icon
                  name={checked ? "checkmark.circle.fill" : "circle"}
                  size={20}
                  color={theme.icon}
                />
              </Pressable>
            );
          })}
        </>
      )}
      <Button
        fullWidth
        label={deleting ? m(msg("Delete group")) : existing ? m(msg("Save")) : m(msg("Create"))}
        disabled={!deleting && !valid}
        onPress={confirm}
      />
      {existing ? (
        <Button
          fullWidth
          tone="text"
          label={deleting ? m(msg("Cancel")) : m(msg("Delete group"))}
          onPress={() => setDeleting(!deleting)}
        />
      ) : null}
    </ScrollPage>
  );
}
