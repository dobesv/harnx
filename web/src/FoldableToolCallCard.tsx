import React, { useContext } from 'react';
import { ToolCallCard, type ToolCallCardProps } from './ToolCallCard';
import { ToolFoldContext, ToolGroupExpansionContext } from './ToolFoldContext';
import { SubAgentNotesContext } from './SubAgentNotesContext';
import { SubAgentSessionNotes } from './SubAgentSessionNotes';
import type { FoldedGroup } from './toolCoalescing';

/**
 * Every call in a folded run, oldest first, each as an ordinary card. Earlier
 * members also get their sub-agent rows here, since their own messages hide
 * them; the latest member's rows stay under its message.
 */
const CoalescedMembers: React.FC<{ group: FoldedGroup }> = ({ group }) => {
  const { notes, openSession } = useContext(SubAgentNotesContext);
  const latestId = group.members[group.members.length - 1]?.callId;
  return (
    <div className="aui-tool-call-group" role="list" aria-label={`${group.members.length} folded calls`}>
      {group.members.map((member) => {
        const memberNotes = member.callId === latestId
          ? []
          : notes.filter((note) => note.toolCallId === member.callId);
        return (
          <div key={member.callId} className="aui-tool-call-group-member" role="listitem">
            <ToolCallCard
              toolName={member.part.toolName as string}
              args={member.part.args as any}
              argsText={member.part.argsText}
              result={member.part.result}
              isError={member.part.isError}
              status={member.status as any}
              toolCallId={member.callId}
            />
            <SubAgentSessionNotes notes={memberNotes} onOpen={openSession} />
          </div>
        );
      })}
    </div>
  );
};

/**
 * Tool part renderer that applies the thread fold: earlier members of a run
 * render nothing, and the latest member renders the group card with ×N.
 */
export const FoldableToolCallCard: React.FC<ToolCallCardProps> = (props) => {
  const fold = useContext(ToolFoldContext);
  const expansion = useContext(ToolGroupExpansionContext);
  const id = typeof props.toolCallId === 'string' ? props.toolCallId : undefined;
  if (id !== undefined && fold.hidden.has(id)) return null;
  const group = id !== undefined ? fold.groupsByLatest.get(id) : undefined;
  if (!group) return <ToolCallCard {...props} />;
  // The first member stays the same as the run grows, so it names the run.
  const runId = group.members[0].callId;
  return (
    <ToolCallCard
      {...props}
      groupExpanded={expansion?.isExpanded(runId)}
      onGroupExpandedChange={expansion ? (open) => expansion.setExpanded(runId, open) : undefined}
      coalescedCount={group.members.length}
      renderCoalescedMembers={() => <CoalescedMembers group={group} />}
    />
  );
};
