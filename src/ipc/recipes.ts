import {
  type Binding_Deserialize,
  commands,
  type MlInputSlot_Serialize,
  type NodeId,
  type PreAnalysisStep,
  type RangePart,
  type RecipeDto_Serialize,
  type RecipeImportedDto,
  type RecipeNote,
  type RecipeSummaryDto,
  type SettingKey,
  type Source,
  type StarterMediaKindDto,
  type StarterRecipeMetaDto,
  type TimeAnchor,
} from './generated/recipes';
import { unwrap } from './result';

/** 1 件のレシピ（文書・結び付け・ML 入力・事前解析・旧バージョンのマーク）。 */
export type RecipeDto = RecipeDto_Serialize;
/** 作る・差し替えるときに渡す結び付け。 */
export type RecipeBinding = Binding_Deserialize;
/** 記号 ML 入力スロット（`schema: 2`）。 */
export type MlInputSlot = MlInputSlot_Serialize;
/** 事前解析ステップ（読み取り・入力共用）。 */
export type { PreAnalysisStep };
/** 作る・差し替えるときに渡す事前解析ステップ。 */
export type PreAnalysisStepInput = PreAnalysisStep;

export type {
  RangePart,
  RecipeImportedDto,
  RecipeNote,
  RecipeSummaryDto,
  SettingKey,
  Source,
  StarterMediaKindDto,
  StarterRecipeMetaDto,
  TimeAnchor,
};

/** レシピの一覧（サイドバーの並びの順）。 */
export function listRecipes(): Promise<RecipeSummaryDto[]> {
  return unwrap(commands.recipesList());
}

/** 1 件のレシピ。 */
export function getRecipe(id: number): Promise<RecipeDto> {
  return unwrap(commands.recipeGet(id));
}

/** エディタで選んだもの（含めるノード・出力の形式を含めるか・結び付け・事前解析ステップ）。 */
export interface RecipePick {
  /** エディタのセッション。 */
  session: string;
  /** 含めるノード（エディタの文書のノードの ID）。 */
  keep: NodeId[];
  /** 出力の形式を含めるか（偽なら「元と同じ」）。 */
  withFormat: boolean;
  bindings: RecipeBinding[];
  /** 事前解析ステップ（音声の無音自動トリムなど。M32a）。 */
  preSteps?: PreAnalysisStepInput[];
}

/** エディタのヘッドの文書からレシピを作る（レシピとして保存…）。ID を返す。 */
export function createRecipe(name: string, description: string, pick: RecipePick): Promise<number> {
  return unwrap(
    commands.recipeCreate(
      pick.session,
      name,
      description,
      pick.keep,
      pick.withFormat,
      pick.bindings,
      pick.preSteps ?? [],
    ),
  );
}

/** レシピの内容をエディタのヘッドの文書から作り直して差し替える（見本で編集の保存。ID・名前・説明・並びはそのまま）。 */
export function replaceRecipe(id: number, pick: RecipePick): Promise<null> {
  return unwrap(
    commands.recipeReplace(
      id,
      pick.session,
      pick.keep,
      pick.withFormat,
      pick.bindings,
      pick.preSteps ?? [],
    ),
  );
}

/** 名前を変える（重なってよい）。 */
export function renameRecipe(id: number, name: string): Promise<null> {
  return unwrap(commands.recipeRename(id, name));
}

/** 説明を変える（空でよい）。 */
export function describeRecipe(id: number, description: string): Promise<null> {
  return unwrap(commands.recipeDescribe(id, description));
}

/** 並びを変える（`ids` の順。含まれないものは後ろに今の順で）。 */
export function reorderRecipes(ids: number[]): Promise<null> {
  return unwrap(commands.recipesReorder(ids));
}

/** 複製する（「{名前} のコピー」を元のすぐ後ろに）。新しい ID を返す。 */
export function duplicateRecipe(id: number): Promise<number> {
  return unwrap(commands.recipeDuplicate(id));
}

/** すぐ消す（画面は確認してから）。 */
export function deleteRecipe(id: number): Promise<null> {
  return unwrap(commands.recipeDelete(id));
}

/** `.kurarecipe` を書き出す（保存のダイアログで選んだ絶対パス。ライブラリの外）。 */
export function exportRecipe(id: number, path: string): Promise<null> {
  return unwrap(commands.recipeExport(id, path));
}

/** `.kurarecipe` を読み込んで足す（開くダイアログで選んだ絶対パス）。旧バージョンの操作を含めば `notes` にマーク。 */
export function importRecipe(path: string): Promise<RecipeImportedDto> {
  return unwrap(commands.recipeImport(path));
}

/** 組み込みスターターレシピの一覧（静的・読み取り専用。M27 段 3）。 */
export function listStarterRecipes(): Promise<StarterRecipeMetaDto[]> {
  return unwrap(commands.recipesListStarters());
}

/** 組み込みスターターレシピを `sessionId` のライブラリへ追加し、追加後の要約を返す（M27 段 3）。 */
export function importStarterRecipe(id: string, sessionId: number): Promise<RecipeSummaryDto> {
  return unwrap(commands.recipesImportStarter(id, sessionId));
}
