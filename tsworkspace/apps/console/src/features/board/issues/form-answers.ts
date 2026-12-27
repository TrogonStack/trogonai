import { create } from '@bufbuild/protobuf';
import { board } from '@trogonai/proto';

// The answers to one issue form question while it is being filled, and how each becomes the
// IssueFormAnswer the server stores. The rules match the Board page: an empty answer is omitted,
// a required question must be answered, required options must be checked, and an artifact
// reference is an issue ID and a positive artifact number per line.

export const MAX_FILE_BYTES = 256 * 1024;
export const MAX_FILES = 8;
export const MAX_TOTAL_BYTES = 512 * 1024;
export const UPLOAD_HINT = 'Up to eight files per issue, 256 KiB per file and 512 KiB total.';
export const ARTIFACTS_PLACEHOLDER = 'One issue ID and artifact number per line, separated by a space';

export interface QuestionDraft {
  text: string;
  choice: string;
  choices: readonly string[];
  artifacts: string;
  files: readonly File[];
}

/** Returns a message when the files of every upload question together break a per-issue limit. */
export function uploadProblem(files: readonly { size: number }[]): string | undefined {
  if (files.some((file) => file.size > MAX_FILE_BYTES)) return 'Each file must be 256 KiB or smaller.';
  if (files.length > MAX_FILES || files.reduce((size, file) => size + file.size, 0) > MAX_TOTAL_BYTES) {
    return 'Choose up to eight files totaling 512 KiB or less.';
  }
  return undefined;
}

/** The draft a question starts from, filled from its default answer. */
export function initialDraft(question: board.IssueFormQuestion): QuestionDraft {
  const value = question.defaultAnswer?.value;
  return {
    text: value?.case === 'text' ? value.value : '',
    choice: value?.case === 'choice' ? value.value : '',
    choices: value?.case === 'choices' ? [...value.value.values] : [],
    artifacts:
      value?.case === 'artifacts' ? value.value.values.map((ref) => `${ref.issueId} ${ref.number}`).join('\n') : '',
    files: [],
  };
}

/** Parses artifact references, one `<issue id> <artifact number>` per line, or throws. */
export function parseArtifactRefs(label: string, source: string): board.IssueFormArtifactRef[] | undefined {
  const trimmed = source.trim();
  if (!trimmed) return undefined;
  return trimmed.split(/\r?\n/).map((line) => {
    const [issueId, number, extra] = line.trim().split(/\s+/);
    if (!issueId || !/^[1-9]\d*$/.test(number ?? '') || extra !== undefined) {
      throw new Error(`Enter an issue ID and artifact number for ${label}`);
    }
    return create(board.IssueFormArtifactRefSchema, { issueId, number: BigInt(number!) });
  });
}

const answer = (value: board.IssueFormAnswer['value']) => create(board.IssueFormAnswerSchema, { value });

async function encode(files: readonly File[]): Promise<board.IssueFormUpload[]> {
  return Promise.all(
    files.map(async (file) =>
      create(board.IssueFormUploadSchema, { name: file.name, content: new Uint8Array(await file.arrayBuffer()) }),
    ),
  );
}

/** The answer a draft submits, or undefined when it is empty; throws when the draft is not valid. */
export async function readAnswer(
  question: board.IssueFormQuestion,
  draft: QuestionDraft,
): Promise<board.IssueFormAnswer | undefined> {
  const input = question.input;
  let result: board.IssueFormAnswer | undefined;
  switch (input.case) {
    case 'multiSelect': {
      const missing = input.value.requiredOptions.find((option) => !draft.choices.includes(option));
      if (missing !== undefined) throw new Error(`Check ${missing} for ${question.label}`);
      const values = input.value.options.filter((option) => draft.choices.includes(option));
      if (!values.length && question.required) throw new Error(`Choose at least one option for ${question.label}`);
      return values.length
        ? answer({ case: 'choices', value: create(board.IssueFormChoicesSchema, { values }) })
        : undefined;
    }
    case 'select':
      if (draft.choice && !input.value.values.includes(draft.choice)) {
        throw new Error(`Choose a valid option for ${question.label}`);
      }
      result = draft.choice ? answer({ case: 'choice', value: draft.choice }) : undefined;
      break;
    case 'upload': {
      const values = await encode(draft.files);
      result = values.length
        ? answer({ case: 'uploads', value: create(board.IssueFormUploadsSchema, { values }) })
        : undefined;
      break;
    }
    case 'artifacts': {
      const values = parseArtifactRefs(question.label, draft.artifacts);
      result = values
        ? answer({ case: 'artifacts', value: create(board.IssueFormArtifactRefsSchema, { values }) })
        : undefined;
      break;
    }
    default:
      result = draft.text ? answer({ case: 'text', value: draft.text }) : undefined;
  }
  if (!result && question.required) throw new Error(`Answer ${question.label}`);
  return result;
}

/** Every question of a form in order. */
export function questionsOf(form: board.IssueFormDefinition): board.IssueFormQuestion[] {
  return form.elements.flatMap((element) => (element.element.case === 'question' ? [element.element.value] : []));
}

/** Builds the answers map for a submission, validating the combined uploads first. */
export async function readAnswers(
  form: board.IssueFormDefinition,
  drafts: Readonly<Record<string, QuestionDraft>>,
): Promise<Record<string, board.IssueFormAnswer>> {
  const questions = questionsOf(form);
  const problem = uploadProblem(questions.flatMap((question) => drafts[question.id]?.files ?? []));
  if (problem) throw new Error(problem);
  const answers: Record<string, board.IssueFormAnswer> = {};
  for (const question of questions) {
    const value = await readAnswer(question, drafts[question.id] ?? initialDraft(question));
    if (value) answers[question.id] = value;
  }
  return answers;
}
