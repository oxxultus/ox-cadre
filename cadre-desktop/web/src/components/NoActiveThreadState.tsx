import { T } from "gt-react";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "./ui/empty";
import { SidebarInset } from "./ui/sidebar";
import { isElectron } from "../env";
import { CadreMark } from "./CadreMark";
import { WorkspacePageHeader } from "./WorkspacePageHeader";

export function NoActiveThreadState() {
  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden overscroll-y-none">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-x-hidden">
        <WorkspacePageHeader electron={isElectron} className="border-b border-border">
          {isElectron ? (
            <span className="text-xs text-muted-foreground/50">
              <T>No active thread</T>
            </span>
          ) : (
            <div className="flex items-center gap-2">
              <span className="text-sm font-medium text-foreground md:text-muted-foreground/60">
                <T>No active thread</T>
              </span>
            </div>
          )}
        </WorkspacePageHeader>

        <Empty className="flex-1">
          <div data-cadre-panel="welcome" className="w-full max-w-lg px-5 py-9 sm:px-8 sm:py-12">
            <EmptyHeader className="max-w-none">
              <CadreMark className="mb-5 size-16" />
              <EmptyTitle>
                <T>Pick a thread to continue</T>
              </EmptyTitle>
              <EmptyDescription>
                <T>Select an existing thread or create a new one to get started.</T>
              </EmptyDescription>
            </EmptyHeader>
          </div>
        </Empty>
      </div>
    </SidebarInset>
  );
}
