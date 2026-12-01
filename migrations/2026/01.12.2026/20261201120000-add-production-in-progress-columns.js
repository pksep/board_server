'use strict';

module.exports = {
  /** @returns {Promise<void>} Без выбора производство использует статус колонки. */
  async up(queryInterface, Sequelize) {
    const columns = await queryInterface.describeTable('projects');
    if (columns.production_in_progress_column_ids) return;

    await queryInterface.addColumn(
      'projects',
      'production_in_progress_column_ids',
      {
        type: Sequelize.ARRAY(Sequelize.INTEGER),
        allowNull: false,
        defaultValue: []
      }
    );
  },

  /** @returns {Promise<void>} Удаляет сохранённый выбор производственных колонок. */
  async down(queryInterface) {
    const columns = await queryInterface.describeTable('projects');
    if (!columns.production_in_progress_column_ids) return;

    await queryInterface.removeColumn(
      'projects',
      'production_in_progress_column_ids'
    );
  }
};
