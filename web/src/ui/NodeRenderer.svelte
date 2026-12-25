<script lang="ts">
  import type {
    ActionButtonWidget,
    AvatarStackWidget,
    AvatarWidget,
    BadgeWidget,
    BrandWidget,
    ButtonWidget,
    CardWidget,
    ColorsWidget,
    CustomWidget,
    DockWidget,
    GridWidget,
    SegmentedWidget,
    SelectWidget,
    ThumbnailCardWidget,
    ToggleWidget,
    DialogWidget,
    FieldWidget,
    GroupWidget,
    IconButtonWidget,
    IslandWidget,
    BoardMarkWidget,
    ProgressWidget,
    KbdWidget,
    PopoverWidget,
    RowWidget,
    SliderWidget,
    StackWidget,
    StepperWidget,
    StrokeButtonWidget,
    DragHandleWidget,
    StrokeRowWidget,
    SwatchButtonWidget,
    TabsWidget,
    TextStyledWidget,
    TextWidget,
    ToastWidget,
    TooltipWidget,
    UiNode,
    Widget,
  } from './types';
  import { getUiContext } from './context';
  import Stack from './widgets/Stack.svelte';
  import Row from './widgets/Row.svelte';
  import Group from './widgets/Group.svelte';
  import Dialog from './widgets/Dialog.svelte';
  import Text from './widgets/Text.svelte';
  import TextStyled from './widgets/TextStyled.svelte';
  import Button from './widgets/Button.svelte';
  import ActionButton from './widgets/ActionButton.svelte';
  import IconButton from './widgets/IconButton.svelte';
  import StrokeRow from './widgets/StrokeRow.svelte';
  import StrokeButton from './widgets/StrokeButton.svelte';
  import DragHandle from './widgets/DragHandle.svelte';
  import SwatchButton from './widgets/SwatchButton.svelte';
  import Field from './widgets/Field.svelte';
  import Island from './widgets/Island.svelte';
  import Avatar from './widgets/Avatar.svelte';
  import AvatarStack from './widgets/AvatarStack.svelte';
  import Badge from './widgets/Badge.svelte';
  import Slider from './widgets/Slider.svelte';
  import Tooltip from './widgets/Tooltip.svelte';
  import Toast from './widgets/Toast.svelte';
  import Brand from './widgets/Brand.svelte';
  import Divider from './widgets/Divider.svelte';
  import Popover from './widgets/Popover.svelte';
  import Menu from './widgets/Menu.svelte';
  import Tabs from './widgets/Tabs.svelte';
  import BoardMark from './widgets/BoardMark.svelte';
  import Progress from './widgets/Progress.svelte';
  import Kbd from './widgets/Kbd.svelte';
  import Stepper from './widgets/Stepper.svelte';
  import Custom from './widgets/Custom.svelte';
  import Grid from './widgets/Grid.svelte';
  import Toggle from './widgets/Toggle.svelte';
  import Segmented from './widgets/Segmented.svelte';
  import Select from './widgets/Select.svelte';
  import Colors from './widgets/Colors.svelte';
  import Card from './widgets/Card.svelte';
  import Dock from './widgets/Dock.svelte';
  import ThumbnailCard from './widgets/ThumbnailCard.svelte';

  const KNOWN_TYPES = new Set([
    'dragHandle',
    'stack',
    'row',
    'group',
    'dialog',
    'text',
    'textStyled',
    'button',
    'actionButton',
    'iconButton',
    'strokeRow',
    'strokeButton',
    'swatchButton',
    'field',
    'island',
    'avatar',
    'avatarStack',
    'badge',
    'slider',
    'tooltip',
    'toast',
    'brand',
    'divider',
    'spacer',
    'popover',
    'menu',
    'tabs',
    'boardMark',
    'kbd',
    'stepper',
    'custom',
    'grid',
    'toggle',
    'segmented',
    'select',
    'colors',
    'card',
    'dock',
    'thumbnailCard',
  ]);

  let {
    node,
    panel,
    inRow = false,
    position,
  }: {
    node: UiNode;
    panel: string;
    inRow?: boolean;
    /** Place among its row's children (slide dots name themselves "3 of 10"). */
    position?: { index: number; count: number };
  } = $props();
  const ctx = getUiContext();

  function cast<T>(w: Widget): T {
    return w as unknown as T;
  }

  $effect(() => {
    if (!KNOWN_TYPES.has(node.widget.type)) {
      ctx.warnUnknown(node.widget.type);
    }
  });
</script>

{#if node.widget.type === 'stack'}
  <Stack {node} widget={cast<StackWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'row'}
  <Row {node} widget={cast<RowWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'group'}
  <Group {node} widget={cast<GroupWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'dialog'}
  <Dialog {node} widget={cast<DialogWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'text'}
  <Text {node} widget={cast<TextWidget>(node.widget)} />
{:else if node.widget.type === 'textStyled'}
  <TextStyled {node} widget={cast<TextStyledWidget>(node.widget)} />
{:else if node.widget.type === 'button'}
  <Button {node} widget={cast<ButtonWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'actionButton'}
  <ActionButton {node} widget={cast<ActionButtonWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'iconButton'}
  <IconButton {node} widget={cast<IconButtonWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'strokeRow'}
  <StrokeRow {node} widget={cast<StrokeRowWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'strokeButton'}
  <StrokeButton {node} widget={cast<StrokeButtonWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'dragHandle'}
  <DragHandle {node} widget={cast<DragHandleWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'swatchButton'}
  <SwatchButton {node} widget={cast<SwatchButtonWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'field'}
  <Field {node} widget={cast<FieldWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'island'}
  <Island {node} widget={cast<IslandWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'avatar'}
  <Avatar {node} widget={cast<AvatarWidget>(node.widget)} />
{:else if node.widget.type === 'avatarStack'}
  <AvatarStack {node} widget={cast<AvatarStackWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'badge'}
  <Badge {node} widget={cast<BadgeWidget>(node.widget)} />
{:else if node.widget.type === 'slider'}
  <Slider {node} widget={cast<SliderWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'tooltip'}
  <Tooltip {node} widget={cast<TooltipWidget>(node.widget)} />
{:else if node.widget.type === 'toast'}
  <Toast {node} widget={cast<ToastWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'brand'}
  <Brand {node} widget={cast<BrandWidget>(node.widget)} />
{:else if node.widget.type === 'divider'}
  <Divider {node} {inRow} />
{:else if node.widget.type === 'spacer'}
  <div class="miref-spacer" data-node-id={node.id} aria-hidden="true"></div>
{:else if node.widget.type === 'popover'}
  <Popover {node} widget={cast<PopoverWidget>(node.widget)} {panel} {inRow} />
{:else if node.widget.type === 'menu'}
  <Menu {node} {panel} />
{:else if node.widget.type === 'tabs'}
  <Tabs {node} widget={cast<TabsWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'boardMark'}
  <BoardMark {node} widget={cast<BoardMarkWidget>(node.widget)} />
{:else if node.widget.type === 'progress'}
  <Progress {node} widget={cast<ProgressWidget>(node.widget)} />
{:else if node.widget.type === 'kbd'}
  <Kbd {node} widget={cast<KbdWidget>(node.widget)} />
{:else if node.widget.type === 'stepper'}
  <Stepper {node} widget={cast<StepperWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'grid'}
  <Grid {node} widget={cast<GridWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'toggle'}
  <Toggle {node} widget={cast<ToggleWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'segmented'}
  <Segmented {node} widget={cast<SegmentedWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'select'}
  <Select {node} widget={cast<SelectWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'colors'}
  <Colors {node} widget={cast<ColorsWidget>(node.widget)} {panel} {inRow} />
{:else if node.widget.type === 'card'}
  <Card {node} widget={cast<CardWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'dock'}
  <Dock {node} widget={cast<DockWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'thumbnailCard'}
  <ThumbnailCard {node} widget={cast<ThumbnailCardWidget>(node.widget)} {panel} />
{:else if node.widget.type === 'custom'}
  <Custom {node} widget={cast<CustomWidget>(node.widget)} {panel} {position} />
{/if}
