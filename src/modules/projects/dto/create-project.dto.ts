import { ApiProperty } from '@nestjs/swagger';
import {
  IsNotEmpty,
  IsOptional,
  IsString,
  Matches,
  MinLength,
  MaxLength,
  IsArray,
  ArrayMaxSize,
  ArrayUnique,
  IsInt,
  Max,
  Min,
  IsBoolean,
  IsObject
} from 'class-validator';
import { Type } from 'class-transformer';
import { ValidateNested } from 'class-validator';
import { ProjectTaskAttributeDto } from './project-task-attribute.dto';
import { ProjectTaskPermissionsDto } from './project-task-permissions.dto';

export class CreateProjectDto {
  @ApiProperty({
    type: ProjectTaskPermissionsDto,
    required: false,
    nullable: true
  })
  @IsOptional()
  @IsObject()
  @ValidateNested()
  @Type(() => ProjectTaskPermissionsDto)
  taskPermissions?: ProjectTaskPermissionsDto | null;

  @ApiProperty({
    default: false,
    description: 'Сохраняемая настройка отображения проекта на производстве'
  })
  @IsOptional()
  @IsBoolean()
  showInProduction?: boolean;

  @ApiProperty({ type: [Number], required: false })
  @IsOptional()
  @IsArray()
  @ArrayUnique()
  @IsInt({ each: true })
  @Min(1, { each: true })
  @Max(2147483647, { each: true })
  productionInProgressColumnIds?: number[];

  @ApiProperty({
    default: true,
    description: 'Значения атрибутов меняют только контроллеры задачи'
  })
  @IsOptional()
  @IsBoolean()
  attributesOwnerOnly?: boolean;

  @ApiProperty({ example: 'Мой проект', description: 'Название проекта' })
  @IsString()
  @IsNotEmpty({ message: 'Название проекта обязательно' })
  @MaxLength(255)
  title: string;

  @ApiProperty({
    example: 'PRJ',
    description: 'Уникальный префикс (мин. 3 англ. буквы)'
  })
  @IsString()
  @IsNotEmpty({ message: 'Префикс обязателен' })
  @MinLength(3, { message: 'Префикс должен содержать минимум 3 символа' })
  @MaxLength(10, { message: 'Префикс не более 10 символов' })
  @Matches(/^[A-Za-z]+$/, {
    message: 'Префикс должен содержать только английские буквы'
  })
  prefix: string;

  @ApiProperty({ example: 'Описание', description: 'Описание проекта' })
  @IsOptional()
  @IsString()
  @MaxLength(10000)
  description?: string;

  @ApiProperty({ example: [1, 2], description: 'ID участников' })
  @IsOptional()
  @IsArray()
  @ArrayMaxSize(500)
  @ArrayUnique()
  @IsInt({ each: true })
  @Min(1, { each: true })
  membersIds?: number[];

  @ApiProperty({
    type: [ProjectTaskAttributeDto],
    description: 'Пользовательские атрибуты задач проекта'
  })
  @IsOptional()
  @IsArray()
  @ArrayMaxSize(50)
  @ValidateNested({ each: true })
  @Type(() => ProjectTaskAttributeDto)
  taskAttributeDefinitions?: ProjectTaskAttributeDto[];
}
