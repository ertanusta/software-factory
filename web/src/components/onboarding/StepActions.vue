<template>
  <!-- Sticky in the thumb zone on phones, normal flow on large screens -->
  <div
    class="sticky bottom-0 -mx-4 mt-8 flex gap-3 border-t bg-background/85 px-4 py-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] backdrop-blur-md
           sm:static sm:mx-0 sm:border-0 sm:bg-transparent sm:px-0 sm:py-0 sm:backdrop-blur-none
           [&>*]:flex-1 sm:[&>*]:flex-none sm:justify-between"
  >
    <slot />
  </div>
</template>
